//! Continuous practice does not insert learning tasks, rewards, or daily check-ins.
use super::*;
use crate::{auth::extract::AuthUser, cefr, learning_tasks::repository::learner};
use rand::seq::SliceRandom;

#[derive(Clone, Copy)]
enum Command {
    Open,
    Answer(Uuid, Uuid),
    Next(Uuid),
}
#[derive(sqlx::FromRow)]
struct Session {
    question_id: Uuid,
    item_id: Uuid,
    options: DbJson<Vec<FreePracticeOption>>,
    correct_id: Uuid,
    chosen_id: Option<Uuid>,
    previous_id: Option<Uuid>,
}
#[derive(sqlx::FromRow)]
struct Card {
    id: Uuid,
    entry_id: Uuid,
    word: String,
    uk: String,
    ipa_us: Option<String>,
    ipa_gb: Option<String>,
    pos: String,
    draft: DbJson<RecognitionDraft>,
}
const CARD: &str = "SELECT l.id,l.entry_id,s.word,s.material->>'british_word' AS uk,s.material->>'ipa_us' AS ipa_us,s.material->>'ipa_gb' AS ipa_gb,s.pos,l.draft
FROM recognition.live l JOIN recognition.sources s ON s.id=l.source_id";

async fn draw(
    tx: &mut Tx<'_>,
    user: Uuid,
    level: &str,
    ceiling: &str,
    profile: &str,
    previous: Option<Uuid>,
) -> Result<(Session, Card), AppError> {
    // The number to avoid scales down for short lists. Never skip an available unseen entry.
    let sql=format!("WITH members AS MATERIALIZED (
        SELECT DISTINCT entry_id FROM recognition.live WHERE entry_level=$2 AND level=ANY(public.cefr_levels_through($3))
    ), candidates AS (
        SELECT m.entry_id,p.last_correct,p.last_answered,p.attempts,
        row_number() OVER(ORDER BY p.last_answered DESC NULLS LAST) recency,count(*) OVER() AS n
        FROM members m LEFT JOIN recognition.progress p ON p.entry_id=m.entry_id AND p.user_id=$1
    ), picked AS (
        SELECT entry_id FROM candidates
        ORDER BY (attempts IS NOT NULL), (recency<=least(4,n-1) AND attempts IS NOT NULL),
        (CASE WHEN last_correct=false AND attempts<3 THEN 0 ELSE 1 END),last_answered NULLS FIRST,random() LIMIT 1
    )
    {CARD} JOIN picked k ON k.entry_id=l.entry_id WHERE l.entry_level=$2 AND l.level=ANY(public.cefr_levels_through($3))
    ORDER BY random() LIMIT 1");
    let card: Card = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(user)
        .bind(level)
        .bind(ceiling)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| conflict("词表已更新，请重新载入"))?;
    let mut options = std::iter::once(card.draft.short_definition.clone())
        .chain(card.draft.distractors.iter().map(|x| x.definition.clone()))
        .map(|text| FreePracticeOption {
            id: uuid::Builder::from_random_bytes(rand::random()).into_uuid(),
            text,
        })
        .collect::<Vec<_>>();
    let correct_id = options[0].id;
    options.shuffle(&mut rand::rng());
    let current = Session {
        question_id: Uuid::now_v7(),
        item_id: card.id,
        options: DbJson(options),
        correct_id,
        chosen_id: None,
        previous_id: previous,
    };
    sqlx::query("INSERT INTO recognition.sessions(user_id,level,profile,question_id,item_id,options,correct_id,previous_id)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(user_id,level,profile) DO UPDATE SET question_id=EXCLUDED.question_id,
        item_id=EXCLUDED.item_id,options=EXCLUDED.options,correct_id=EXCLUDED.correct_id,chosen_id=NULL,previous_id=EXCLUDED.previous_id,updated_at=now()")
        .bind(user).bind(level).bind(profile).bind(current.question_id).bind(current.item_id).bind(&current.options)
        .bind(correct_id).bind(previous).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok((current, card))
}

async fn perform(
    state: &AppState,
    auth: &AuthUser,
    requested: Option<String>,
    cmd: Command,
) -> Result<Json<FreePractice>, AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let user = auth.subject;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("free-practice:{user}"))
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let ctx = learner(&mut tx, auth).await?;
    let account = ctx.cefr_level;
    let region = ctx.english_variant;
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('lexicon_next.list-writer',0))",
    )
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let lists:Vec<FreePracticeList>=sqlx::query_as("SELECT l.entry_level AS level,count(DISTINCT l.entry_id) AS total,count(DISTINCT p.entry_id) AS practiced
        FROM recognition.live l LEFT JOIN recognition.progress p ON p.user_id=$1 AND p.entry_id=l.entry_id
        WHERE l.level=ANY(public.cefr_levels_through($2)) GROUP BY l.entry_level ORDER BY array_position(public.cefr_levels_through($2),l.entry_level)")
        .bind(user).bind(&account).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    let last: Option<String> = sqlx::query_scalar(
        "SELECT level FROM recognition.selection WHERE user_id=$1 AND account_level=$2",
    )
    .bind(user)
    .bind(&account)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if let Some(v) = requested.as_deref()
        && (!cefr::within_level(v, &account) || !lists.iter().any(|q| q.level == v))
    {
        return Err(invalid("词表暂无可用题目或超出了当前等级"));
    }
    let explicit_selection = requested.is_some();
    let chosen = requested
        .or(last)
        .filter(|l| lists.iter().any(|x| &x.level == l))
        .or_else(|| lists.last().map(|l| l.level.clone()))
        .unwrap_or_else(|| account.clone());
    let row = lists.iter().find(|l| l.level == chosen);
    let total = row.map_or(0, |l| l.total);
    let practiced = row.map_or(0, |l| l.practiced);
    let mut view = FreePractice {
        account_level: account.clone(),
        profile: region.clone(),
        level: chosen.clone(),
        total,
        practiced,
        lists,
        question: None,
        feedback: None,
    };
    if total == 0 {
        if !matches!(cmd, Command::Open) {
            return Err(conflict("题目来源已失效，请刷新"));
        }
        return Ok(Json(view));
    }
    if explicit_selection {
        sqlx::query("INSERT INTO recognition.selection(user_id,account_level,level) VALUES($1,$2,$3)
            ON CONFLICT(user_id) DO UPDATE SET level=$3,account_level=$2 WHERE (recognition.selection.level,recognition.selection.account_level) IS DISTINCT FROM ($3,$2)")
            .bind(user).bind(&account).bind(&chosen).execute(&mut *tx).await.map_err(AppError::internal)?;
    }
    let saved:Option<Session>=sqlx::query_as("SELECT question_id,item_id,options,correct_id,chosen_id,previous_id FROM recognition.sessions WHERE user_id=$1 AND level=$2 AND profile=$3 FOR UPDATE")
        .bind(user).bind(&chosen).bind(&region).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
    let old = match saved {
        Some(session) => {
            let sql = format!(
                "{CARD} WHERE l.id=$1 AND l.entry_level=$2 AND l.level=ANY(public.cefr_levels_through($3))"
            );
            let card: Option<Card> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(session.item_id)
                .bind(&chosen)
                .bind(&account)
                .fetch_optional(&mut *tx)
                .await
                .map_err(AppError::internal)?;
            card.map(|card| (session, card))
        }
        None => None,
    };
    let (cursor, card) = match (cmd, old) {
        (Command::Open, None) => draw(&mut tx, user, &chosen, &account, &region, None).await?,
        (Command::Open, Some(x)) => x,
        (Command::Next(id), Some((s, c))) if s.previous_id == Some(id) => (s, c),
        (Command::Next(id), Some((s, _))) if s.question_id == id && s.chosen_id.is_some() => {
            draw(&mut tx, user, &chosen, &account, &region, Some(id)).await?
        }
        (Command::Answer(id, choice), Some((mut s, c))) if s.question_id == id => {
            if !s.options.iter().any(|o| o.id == choice) {
                return Err(invalid("选项不属于当前题"));
            }
            if let Some(prior) = s.chosen_id {
                if prior != choice {
                    return Err(conflict("本题已经作答，请同步当前答案"));
                }
            } else {
                sqlx::query("UPDATE recognition.sessions SET chosen_id=$2,updated_at=now() WHERE question_id=$1")
                    .bind(id).bind(choice).execute(&mut *tx).await.map_err(AppError::internal)?;
                let first:i64=sqlx::query_scalar("INSERT INTO recognition.progress(user_id,entry_id,last_correct) VALUES($1,$2,$3)
                    ON CONFLICT(user_id,entry_id) DO UPDATE SET attempts=recognition.progress.attempts+1,last_correct=$3,last_answered=clock_timestamp() RETURNING attempts")
                    .bind(user).bind(c.entry_id).bind(choice==s.correct_id).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
                s.chosen_id = Some(choice);
                if first == 1 {
                    view.practiced += 1;
                    for row in &mut view.lists {
                        if row.level == chosen {
                            row.practiced += 1;
                        }
                    }
                }
            }
            (s, c)
        }
        _ => return Err(conflict("当前题目已变化或尚未作答，请刷新")),
    };
    let british = region == "BrE";
    view.question = Some(FreePracticeQuestion {
        id: cursor.question_id,
        ipa: if british { card.ipa_gb } else { card.ipa_us },
        word: if british { card.uk } else { card.word },
        entry_id: card.entry_id,
        pos: card.pos,
        sentence: if british {
            card.draft.0.gb_sentence
        } else {
            card.draft.0.us_sentence
        },
        options: cursor.options.0,
    });
    view.feedback = cursor.chosen_id.map(|chosen_id| FreePracticeFeedback {
        chosen_id,
        correct_id: cursor.correct_id,
        correct: cursor.correct_id == chosen_id,
    });
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(view))
}

#[utoipa::path(post,path="/api/v1/me/free-practice",operation_id="open_free_practice",tag="free-practice",request_body=FreePracticeOpen,security(("bearer_auth"=[])),responses((status=200,body=FreePractice),(status=401),(status=403),(status=409),(status=422)))]
pub(crate) async fn open(
    State(s): State<AppState>,
    a: AuthUser,
    ApiJson(i): ApiJson<FreePracticeOpen>,
) -> Result<Json<FreePractice>, AppError> {
    perform(&s, &a, i.level, Command::Open).await
}
#[utoipa::path(post,path="/api/v1/me/free-practice/answer",operation_id="answer_free_practice",tag="free-practice",request_body=FreePracticeAnswer,security(("bearer_auth"=[])),responses((status=200,body=FreePractice),(status=401),(status=403),(status=409),(status=422)))]
pub(crate) async fn answer(
    State(s): State<AppState>,
    a: AuthUser,
    ApiJson(i): ApiJson<FreePracticeAnswer>,
) -> Result<Json<FreePractice>, AppError> {
    perform(&s, &a, None, Command::Answer(i.question_id, i.option_id)).await
}
#[utoipa::path(post,path="/api/v1/me/free-practice/next",operation_id="advance_free_practice",tag="free-practice",request_body=FreePracticeAdvance,security(("bearer_auth"=[])),responses((status=200,body=FreePractice),(status=401),(status=403),(status=409),(status=422)))]
pub(crate) async fn advance(
    State(s): State<AppState>,
    a: AuthUser,
    ApiJson(i): ApiJson<FreePracticeAdvance>,
) -> Result<Json<FreePractice>, AppError> {
    perform(&s, &a, None, Command::Next(i.question_id)).await
}
