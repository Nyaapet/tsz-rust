use super::material::{Proposal, Term};
use super::*;
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Anchor {
    us_sentence: String,
    gb_sentence: String,
    previous: [String; 3],
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Profile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
    pub short_definition: String,
    pub topic: String,
    pub neighbors: Vec<String>,
    pub avoid: Vec<String>,
    pub independent: bool,
    #[serde(default)]
    pub role_only: bool,
    pub requires_human_review: bool,
}

pub(super) fn unavailable() -> AppError {
    AppError::unavailable(
        ErrorCode::ServiceUnavailable,
        "AI 补齐暂不可用，可用规则补齐并人工审核",
    )
}
#[derive(Deserialize)]
struct Suggested {
    #[serde(default)]
    assessment: Option<Value>,
    category: String,
    short_definition: String,
    us_sentence: String,
    gb_sentence: String,
    common_text: bool,
    choices: Vec<usize>,
    warnings: Vec<String>,
    requires_human_review: bool,
}
pub(super) async fn suggest(
    state: &AppState,
    item: Uuid,
    t: &Term,
    pool: &[Term],
    profile: &Profile,
    patterns: &[Value],
) -> Result<(Proposal, Vec<String>, Option<Value>), AppError> {
    if pool.len() < 3 || profile.short_definition.is_empty() {
        return Ok((
            Proposal {
                short_definition: profile.short_definition.clone(),
                category: t.category.clone(),
                ..Default::default()
            },
            vec!["候选或独立短义不足，需人工补齐".into()],
            None,
        ));
    }
    let choices = pool
        .iter()
        .take(48)
        .map(|v| {
            [
                v.word.as_str(),
                v.british_word.as_str(),
                v.default_label.as_str(),
            ]
        })
        .collect::<Vec<_>>();
    let mut request = source(item, t);
    // Only Rust may supply the attested evidence. A suggested gloss is
    // checked against its own meaning, even when no literal replacement fits.
    request["substitution_policy"] = json!("cascade");
    request["teaching"] = curriculum::project(t, pool);
    request["peer_evidence"]=json!(pool.iter().map(|p| {
        let bounded=|x:&String| x.chars().take(250).collect::<String>();
        json!({
            "glosses":p.equivalents.iter().chain(&p.definitions).take(6).map(bounded).collect::<Vec<_>>(),
            "english":p.english.iter().take(2).map(bounded).collect::<Vec<_>>()
        })
    }).collect::<Vec<_>>());
    {
        let ids = std::iter::once(t.id)
            .chain(pool.iter().map(|v| v.id))
            .collect::<Vec<_>>();
        let syntax: Vec<DbJson<Value>> = sqlx::query_scalar(
            "SELECT y.syntax FROM unnest($1::uuid[]) WITH ORDINALITY a(id,n)
             JOIN recognition.source_syntax y ON y.id=a.id ORDER BY a.n",
        )
        .bind(&ids)
        .fetch_all(&state.pool)
        .await
        .map_err(AppError::internal)?;
        if syntax.len() != ids.len() {
            return Err(unavailable());
        }
        request["syntax"] = syntax[0].0.clone();
        request["pool_syntax"] = json!(&syntax[1..]);
        if let Some(mut history) = baseline(state, item).await? {
            // The old short gloss has no authority to change the selected sense.
            if history["short_definition"] == profile.short_definition {
                history
                    .as_object_mut()
                    .ok_or_else(unavailable)?
                    .remove("short_definition");
                if let Some(DbJson(original))=sqlx::query_scalar::<_, DbJson<Value>>(
                    "SELECT jsonb_build_object('us_sentence',us_sentence,'gb_sentence',gb_sentence,'previous',previous)
                     FROM recognition.option_seeds WHERE source_id=$1 AND label=$2")
                    .bind(t.id).bind(&profile.short_definition)
                    .fetch_optional(&state.pool).await.map_err(AppError::internal)?{
                    request["original"]=original;
                }
                request["history"] = history;
            }
        }
    }
    request["pool"] = json!(choices);
    request["patterns"] = json!(patterns);
    // Give the sense auditor a bounded set of other readings, never a new answer source.
    request["other_readings"] = json!(
        pool.iter()
            .map(|p| p
                .other_meanings
                .iter()
                .filter(|x| x.chars().count() <= 14)
                .take(5)
                .collect::<Vec<_>>())
            .collect::<Vec<_>>()
    );
    request["categories"] = json!(material::categories());
    let mut current = profile.clone();
    if let Some(anchor) = current.anchor.take() {
        request["anchor"] = json!(anchor);
    }
    request["profile"] = json!(current);
    request["preferred_category"] = json!(t.category);
    let mut resp: Suggested = send(state, "", &request).await?;
    // An unmarked legacy response cannot qualify as a screened candidate.
    if resp.warnings.is_empty()
        && !verified(
            resp.assessment.as_ref(),
            &resp.choices,
            &profile.short_definition,
        )
    {
        resp.warnings
            .push("缺少与当前组合一致的独立盲答、遮词或中文干扰性证据".into());
    }
    let evidence = resp.assessment.take().map(|mut check| {
        // A later change to the ranking must not change the interpretation
        // of a recorded candidate number. Index zero denotes the target.
        if let Some(record) = check.as_object_mut() {
            record.insert(
                "sources".into(),
                json!(
                    std::iter::once(t)
                        .chain(pool.iter())
                        .map(|p| json!([p.id, p.default_label]))
                        .collect::<Vec<_>>()
                ),
            );
            record.insert("version".into(), json!(5));
            record.insert("teaching".into(), request["teaching"].take());
        }
        check
    });
    if resp.short_definition != profile.short_definition {
        return Err(unavailable());
    }
    let (mut draft, mut warnings) = resolve(resp, pool, choices.len())?;
    if let Some(anchor) = &profile.anchor {
        if draft.distractors.is_empty() {
            draft.us_sentence.clone_from(&anchor.us_sentence);
            draft.gb_sentence.clone_from(&anchor.gb_sentence);
            warnings.push("未找到可替换的干扰项".into());
        } else if draft.us_sentence != anchor.us_sentence
            || draft.gb_sentence != anchor.gb_sentence
            || draft.distractors.iter().all(|p| {
                anchor
                    .previous
                    .iter()
                    .any(|w| w.eq_ignore_ascii_case(&p.word))
            })
        {
            return Err(unavailable());
        }
    }
    Ok((draft, warnings, evidence))
}

async fn baseline(state: &AppState, item: Uuid) -> Result<Option<Value>, AppError> {
    sqlx::query_scalar("SELECT baseline FROM recognition.items WHERE id=$1")
        .bind(item)
        .fetch_one(&state.pool)
        .await
        .map_err(AppError::internal)
}
fn source(item: Uuid, t: &Term) -> Value {
    let examples: Vec<_> = t
        .examples
        .iter()
        .filter(|v| crate::cefr::within_level(&v.level, &t.level))
        .take(6)
        .map(|v| [&v.locale, &v.text])
        .collect();
    json!({
        "request_id":item,"us":t.word,"gb":t.british_word,"pos":t.pos,"level":t.level,
        "definitions":t.definitions,"english":t.english,"equivalents":t.equivalents,
        "excluded":t.other_meanings,"examples":examples
    })
}
pub(super) async fn prepare(state: &AppState, item: Uuid, t: &Term) -> Result<Profile, AppError> {
    let mut body = source(item, t);
    let DbJson(syntax): DbJson<Value> =
        sqlx::query_scalar("SELECT syntax FROM recognition.source_syntax WHERE id=$1")
            .bind(t.id)
            .fetch_one(&state.pool)
            .await
            .map_err(AppError::internal)?;
    body["syntax"] = syntax;
    let mut p: Profile = send(state, "/profile", &body).await?;
    if let Some(b) = baseline(state, item).await?
        && let Some(label) = b["short_definition"].as_str()
        && material::short(label)
        && p.short_definition != label
    {
        // Keep the previous task's target stable for an independent stem check.
        // It can never introduce a new standalone label into the general pool.
        p.short_definition = label.into();
        p.independent = false;
    }
    p.role_only = false;
    p.anchor = None;
    if !p.requires_human_review
        || p.neighbors.len() > 24
        || p.avoid.len() > 20
        || p.topic.chars().count() > 48
    {
        return Err(unavailable());
    }
    if !material::short(&p.short_definition) {
        p.short_definition.clone_from(&t.default_label);
        p.independent = !t.context_only && !p.short_definition.is_empty();
    }
    if t.definitions.is_empty() && t.equivalents.is_empty() {
        p.independent = false;
    }
    Ok(p)
}
pub(super) async fn send<T: serde::de::DeserializeOwned>(
    state: &AppState,
    path: &str,
    request: &Value,
) -> Result<T, AppError> {
    let agent = state.vocabulary_agent.as_ref().ok_or_else(unavailable)?;
    let resp = agent
        .client
        .post(format!("{}/v2/lexicon/recognition{path}", agent.base_url))
        .bearer_auth(&agent.outbound_token)
        .timeout(std::time::Duration::from_secs(90))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(request.to_string())
        .send()
        .await
        .map_err(|_| unavailable())?
        .error_for_status()
        .map_err(|_| unavailable())?
        .bytes()
        .await
        .map_err(|_| unavailable())?;
    if resp.len() > 65536 {
        return Err(unavailable());
    }
    serde_json::from_slice(&resp).map_err(|_| unavailable())
}
fn resolve(
    resp: Suggested,
    pool: &[Term],
    limit: usize,
) -> Result<(Proposal, Vec<String>), AppError> {
    if !resp.requires_human_review || resp.choices.len() > 3 {
        return Err(unavailable());
    }
    let mut peers = vec![];
    for n in resp.choices {
        if n == 0 || n > limit {
            return Err(unavailable());
        }
        peers.push(pool[n - 1].peer());
    }
    Ok((
        Proposal {
            category: resp.category,
            short_definition: resp.short_definition,
            us_sentence: resp.us_sentence,
            gb_sentence: resp.gb_sentence,
            common_text: resp.common_text,
            standalone_gloss: false,
            distractors: peers,
        },
        resp.warnings
            .into_iter()
            .map(|w| format!("AI · {w}"))
            .collect(),
    ))
}

fn verified(assessment: Option<&Value>, choices: &[usize], answer: &str) -> bool {
    let Some(a) = assessment else { return false };
    let Some(last) = a["attempts"].as_array().and_then(|v| v.last()) else {
        return false;
    };
    let Some(possible) = last["mask_possible"].as_array() else {
        return false;
    };
    if !matches!(a["route"].as_str(), Some("strict" | "bonus"))
        || last["path"] != a["route"]
        || answer.trim().is_empty()
        || last["confirmed_label"].as_str() != Some(answer)
        || a["dimension"].as_str().is_none_or(|s| s.trim().is_empty())
        || last["cue"] != "none"
        || last["cue_reason"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
        || possible.iter().enumerate().any(|(pos, id)| {
            possible[..pos].contains(id)
                || (*id != json!(0) && !choices.iter().any(|i| *id == json!(i)))
        })
        || last["choices"] != json!(choices)
        || last["reasons"] != json!([])
        || !possible.contains(&json!(0))
        || choices.len() != 3
        || choices.contains(&0)
        || choices
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != 3
    {
        return false;
    }
    choices
        .iter()
        .filter(|&&n| {
            possible.contains(&json!(n))
                && last["links"][n.to_string()]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
        })
        .count()
        >= 2
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn evidence_is_bound_to_the_final_pool_order_and_two_distinct_links() {
        let mut a = json!({"route":"bonus","dimension":"出行方式","attempts":[{"path":"bonus","choices":[4,7,11],
            "cue":"none","confirmed_label":"公交车","cue_reason":"几项均符合出行场景",
            "mask_possible":[0,7,11],"links":{"4":"同类甲","7":"同类乙","11":"同类丙"},"reasons":[]}]});
        assert!(verified(Some(&a), &[4, 7, 11], "公交车"));
        assert!(!verified(Some(&a), &[4, 7, 11], "火车"));
        assert!(!verified(Some(&a), &[4, 11, 7], "公交车"));
        assert!(!verified(None, &[4, 7, 11], "公交车"));
        for field in ["cue", "cue_reason"] {
            let mut partial = a.clone();
            partial["attempts"][0][field] = json!("");
            assert!(!verified(Some(&partial), &[4, 7, 11], "公交车"));
        }
        let mut leak = a.clone();
        leak["attempts"][0]["cue"] = json!("grammar");
        assert!(!verified(Some(&leak), &[4, 7, 11], "公交车"));
        for v in [
            json!([0, 7, 11, 11]),
            json!([0, 7, 11, 19]),
            json!([0, 7, 11, "bad"]),
        ] {
            let mut inconsistent = a.clone();
            inconsistent["attempts"][0]["mask_possible"] = v;
            assert!(!verified(Some(&inconsistent), &[4, 7, 11], "公交车"));
        }
        a["attempts"][0]["mask_possible"] = json!([0, 7, 7]);
        assert!(!verified(Some(&a), &[4, 7, 11], "公交车"));
        a["attempts"][0]["mask_possible"] = json!([4, 7, 11]);
        assert!(!verified(Some(&a), &[4, 7, 11], "公交车"));
    }
}
