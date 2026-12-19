//! Only confirmation previews can be published. Resolve membership episodes,
//! group equal learning settings, and use the same frozen scope for every count.
use super::*;
use crate::teacher_classes::assignment_pool;
use ClassQuestionType as Kind;

pub(in crate::teacher_classes) async fn capabilities(
    state: &AppState,
    tx: &mut Tx<'_>,
) -> Result<ClassTaskQuestionTypesV2> {
    let mut kinds: Vec<_> = [
        Kind::SingleChoice,
        Kind::MultiSelect,
        Kind::Spelling,
        Kind::FollowAlong,
        Kind::Translation,
    ]
    .into_iter()
    .filter(|k| {
        k.legacy()
            .is_some_and(|legacy| type_available(state, legacy))
    })
    .collect();
    if state.learning_skills_enabled
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM learning_dictation_materials WHERE enabled)",
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?
    {
        kinds.push(Kind::Dictation);
    }
    Ok(ClassTaskQuestionTypesV2 {
        assignment_version: 2,
        question_types: kinds,
        business_day: today(tx).await?,
        max_daily_count: 999,
        max_classes: 100,
        max_wordlists: 5,
    })
}

struct Assignment {
    view: TaskPreviewV2,
    people: Vec<Recipient>,
    scope: Scope,
}

fn distinct<T: Ord>(v: &[T]) -> bool {
    v.iter().collect::<BTreeSet<_>>().len() == v.len()
}

fn validate(d: &AssignmentDraft, mode: PreviewMode, caps: &ClassTaskQuestionTypesV2) -> Result<()> {
    let confirm = mode == PreviewMode::Confirm;
    let names = d.name.trim().chars().count();
    if (confirm && names == 0) || names > 50 || d.name.chars().any(char::is_control) {
        return Err(invalid("请输入 1–50 字的任务名称"));
    }
    if !(1..=5).contains(&d.wordlist_ids.len()) || !distinct(&d.wordlist_ids) {
        return Err(invalid("请选择 1–5 份不同的词表"));
    }
    if d.question_type != "configured"
        || d.question_types.is_empty()
        || !distinct(&d.question_types)
        || d.question_types
            .iter()
            .any(|k| !caps.question_types.contains(k))
        || d.minimum_counts
            .iter()
            .any(|(k, n)| !d.question_types.contains(k) || !(0..=i32::MAX as i64).contains(n))
    {
        return Err(invalid("请检查可用题型和每人最低题数"));
    }
    match (d.kind.as_str(), d.daily_count, d.start_date, d.end_date) {
        ("longterm", None, None, None) => {}
        ("daily", Some(1..=999), None, None) if !confirm => {}
        ("daily", Some(1..=999), Some(a), Some(b)) if a >= caps.business_day && b >= a => {}
        _ => {
            return Err(invalid(
                "每日任务需要有效的起止日期及每日题量，长期任务不设置日期或题量",
            ));
        }
    }
    Ok(())
}

async fn targets(
    tx: &mut Tx<'_>,
    owner: Uuid,
    d: &AssignmentDraft,
    write: bool,
) -> Result<(Vec<AssignmentClass>, Vec<Recipient>)> {
    let members: BTreeSet<_> = d.member_ids.iter().copied().collect();
    let ids = match d.target_type {
        AssignmentTarget::Classes if members.is_empty() && distinct(&d.class_ids) => {
            d.class_ids.clone()
        }
        AssignmentTarget::Members
            if !members.is_empty()
                && members.len() == d.member_ids.len()
                && d.class_ids.is_empty() =>
        {
            let rows=sqlx::query_as::<_,(Uuid,Uuid)>("SELECT m.id,m.class_id FROM class_members m JOIN teacher_classes c ON c.id=m.class_id
                WHERE m.id=ANY($1) AND m.status='approved' AND c.teacher_id=$2")
                .bind(&d.member_ids).bind(owner).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
            if rows.len() != members.len() {
                return Err(missing());
            }
            let by_id: BTreeMap<_, _> = rows.into_iter().collect();
            let mut seen = BTreeSet::new();
            d.member_ids
                .iter()
                .map(|id| by_id[id])
                .filter(|id| seen.insert(*id))
                .collect()
        }
        _ => return Err(invalid("请只选择班级或指定学生")),
    };
    if !(1..=100).contains(&ids.len()) {
        return Err(invalid("请选择 1–100 个班级"));
    }
    let mut names = BTreeMap::new();
    for &id in &ids.iter().copied().collect::<BTreeSet<_>>() {
        names.insert(id, owned(tx, owner, id, write).await?);
    }
    let mut people = roster(tx, &ids).await?;
    let mut classes: Vec<_> = ids
        .iter()
        .map(|id| AssignmentClass {
            id: *id,
            name: names[id].clone(),
            member_count: people.iter().filter(|p| p.class_id == *id).count() as i64,
            selected_count: 0,
            participating: 0,
            excluded: 0,
        })
        .collect();
    if !members.is_empty() {
        people.retain(|p| members.contains(&p.member_id));
        if people.len() != members.len() {
            return Err(missing());
        }
    }
    for class in &mut classes {
        class.selected_count = people.iter().filter(|p| p.class_id == class.id).count() as i64
    }
    Ok((classes, people))
}

fn groups(
    d: &AssignmentDraft,
    scope: &Scope,
    profiles: &BTreeMap<String, i64>,
    supply: &BTreeMap<String, BTreeSet<Kind>>,
) -> Result<Vec<AssignmentGroup>> {
    profiles
        .iter()
        .map(|(profile, &student_count)| {
            let settings = sources::settings(profile)?;
            let mut assigned_counts: BTreeMap<_, i64> =
                d.question_types.iter().map(|&k| (k, 0)).collect();
            for goal in scope.goals.iter().filter(|g| &g.profile == profile) {
                *assigned_counts
                    .entry(goal.exercise.class_question_type())
                    .or_default() += 1;
            }
            let gaps = d
                .question_types
                .iter()
                .filter_map(|&k| {
                    let required = d.minimum_counts.get(&k).copied().unwrap_or(0);
                    let actual = assigned_counts[&k];
                    if actual > 0 && actual >= required {
                        return None;
                    }
                    let reason = if !supply.get(profile).is_some_and(|set| set.contains(&k)) {
                        match k {
                            Kind::FollowAlong | Kind::Dictation => "missing_audio",
                            _ => "no_questions",
                        }
                    } else if actual < required {
                        "minimum_counts"
                    } else {
                        "assigned_elsewhere"
                    };
                    Some(AssignmentGap {
                        question_type: k,
                        required,
                        actual,
                        reason: reason.into(),
                    })
                })
                .collect();
            Ok(AssignmentGroup {
                cefr_level: settings.cefr_level,
                english_variant: settings.english_variant,
                student_count,
                total_questions: assigned_counts.values().sum(),
                assigned_counts,
                gaps,
            })
        })
        .collect()
}

// Authorize the exact revision that will be assigned, including for lists
// reached through a class whose fixed work still uses a previous snapshot.
async fn source_labels(tx: &mut Tx<'_>, scope: &Scope) -> Result<Vec<AssignmentSource>> {
    let ids: Vec<_> = scope.grants.iter().map(|g| g.wordlist_id).collect();
    let labels=sqlx::query_as::<_,(Uuid,String,String)>(
        "SELECT w.id,w.name,COALESCE(u.display_name,a.display_name,'')
         FROM wordlists w LEFT JOIN users u ON u.id=w.owner_user_id LEFT JOIN admins a ON a.id=w.owner_admin_id
         WHERE w.id=ANY($1)")
        .bind(ids).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    scope
        .grants
        .iter()
        .map(|g| {
            let (id, name, author_name) = labels
                .iter()
                .find(|(id, _, _)| *id == g.wordlist_id)
                .ok_or_else(changed)?;
            Ok(AssignmentSource {
                id: *id,
                name: name.clone(),
                author_name: author_name.clone(),
                item_count: g.item_count,
                custom_count: g.custom_count,
                is_private: g.public_generation.is_none(),
            })
        })
        .collect()
}

// A first-time learner may have no profile row to lock. Settings writers lock
// the user first. Lock only after projection, without waiting under class locks,
// then read again in a fresh statement before committing recipient snapshots.
async fn verify_recipients(
    tx: &mut Tx<'_>,
    owner: Uuid,
    d: &AssignmentDraft,
    people: &[Recipient],
) -> Result<()> {
    let ids: Vec<_> = people.iter().map(|p| p.student_id).collect();
    sqlx::query("SELECT id FROM users WHERE id=ANY($1) ORDER BY id FOR SHARE NOWAIT")
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(|err| {
            if err.as_database_error().and_then(|db| db.code()).as_deref() == Some("55P03") {
                changed()
            } else {
                AppError::internal(err)
            }
        })?;
    let (_, latest) = targets(tx, owner, d, true).await?;
    if latest != people {
        return Err(changed());
    }
    Ok(())
}

async fn build(
    state: &AppState,
    tx: &mut Tx<'_>,
    owner: Uuid,
    d: &AssignmentDraft,
    mode: PreviewMode,
    write: bool,
) -> Result<Assignment> {
    let caps = capabilities(state, tx).await?;
    if write && d.kind == "daily" && d.start_date.is_some_and(|d| d < caps.business_day) {
        return Err(changed());
    }
    validate(d, mode, &caps)?;
    let (mut classes, people) = targets(tx, owner, d, write).await?;
    let learners: BTreeMap<_, _> = people.iter().map(|p| (p.student_id, p)).collect();
    let mut profiles = BTreeMap::new();
    for profile in learners.values().filter_map(|r| r.profile.as_ref()) {
        *profiles.entry(profile.clone()).or_insert(0i64) += 1;
    }
    let (scope, supply) =
        assignment_pool::prepare(tx, owner, d, &profiles.keys().cloned().collect()).await?;
    let sources = source_labels(tx, &scope).await?;
    let sizes = counts(&scope);
    let groups = groups(d, &scope, &profiles, &supply)?;
    for class in &mut classes {
        class.participating = people
            .iter()
            .filter(|p| p.class_id == class.id && exclusion(p, &sizes).is_none())
            .count() as i64;
        class.excluded = class.selected_count - class.participating;
    }
    let selected_count = learners.len() as i64;
    let missing_settings = learners.values().filter(|p| p.profile.is_none()).count() as i64;
    let participating = learners
        .values()
        .filter(|p| exclusion(p, &sizes).is_none())
        .count() as i64;
    let excluded = selected_count - participating;
    let exclusions = [
        ("missing_settings", missing_settings),
        ("no_questions", excluded - missing_settings),
    ]
    .into_iter()
    .filter(|(_, n)| *n > 0)
    .map(|(reason, count)| AssignmentExclusion {
        reason: reason.into(),
        count,
    })
    .collect();
    let min_questions = sizes.values().min().copied().unwrap_or(0);
    let max_questions = sizes.values().max().copied().unwrap_or(0);
    let days = |total: i64| {
        d.daily_count
            .filter(|_| total > 0)
            .map(|n| (total + n - 1) / n)
    };
    let insufficient_days = match (d.start_date, d.end_date, days(max_questions)) {
        (Some(a), Some(b), Some(needed)) => (b - a).num_days() + 1 < needed,
        _ => false,
    };
    let missing_question_types: Vec<_> = d
        .question_types
        .iter()
        .copied()
        .filter(|k| !supply.values().any(|s| s.contains(k)))
        .collect();
    let mut blocking_reasons = vec![];
    if participating == 0 {
        blocking_reasons.push("no_eligible".into())
    }
    if groups
        .iter()
        .any(|g| g.gaps.iter().any(|gap| gap.required > gap.actual))
    {
        blocking_reasons.push("minimum_counts".into())
    }
    if !missing_question_types.is_empty() {
        blocking_reasons.push("missing_question_types".into())
    }
    if insufficient_days {
        blocking_reasons.push("insufficient_days".into())
    }
    let mut warnings = vec![];
    if excluded > 0 {
        warnings.push("partial".into())
    }
    if groups.iter().any(|g| !g.gaps.is_empty()) {
        warnings.push("limited_coverage".into())
    }
    let private_count = scope
        .grants
        .iter()
        .filter(|g| g.public_generation.is_none())
        .count() as i64;
    let required_private_class_ids = classes
        .iter()
        .filter(|c| private_count > 0 && c.participating > 0)
        .map(|c| c.id)
        .collect();
    let business_day = caps.business_day;
    let preview_revision = fingerprint(&(
        owner,
        d,
        &caps,
        &people,
        &classes,
        &scope.digest,
        &supply,
        &sources,
    ))?;
    let can_publish = blocking_reasons.is_empty() && mode == PreviewMode::Confirm;
    let fingerprint = if can_publish {
        Some(fingerprint(&("publish-v2", &preview_revision))?)
    } else {
        None
    };
    let view = TaskPreviewV2 {
        sources,
        fingerprint,
        preview_revision,
        business_day,
        selected_count,
        participating,
        excluded,
        missing_settings,
        private_count,
        min_questions,
        max_questions,
        insufficient_days,
        can_publish,
        min_learning_days: days(min_questions),
        max_learning_days: days(max_questions),
        required_private_class_ids,
        missing_question_types,
        classes,
        groups,
        exclusions,
        blocking_reasons,
        warnings,
    };
    Ok(Assignment {
        view,
        people,
        scope,
    })
}

pub(in crate::teacher_classes) async fn preview(
    state: &AppState,
    owner: Uuid,
    request: TaskDraftV2,
) -> Result<TaskPreviewV2> {
    let mut tx = teacher(state, owner).await?;
    Ok(
        build(state, &mut tx, owner, &request.draft, request.mode, false)
            .await?
            .view,
    )
}

pub(in crate::teacher_classes) async fn members(
    state: &AppState,
    owner: Uuid,
    input: TaskPreviewMembersInput,
) -> Result<TaskPreviewMembers> {
    if input.page == 0 || !(1..=100).contains(&input.page_size) {
        return Err(invalid("请检查分页"));
    }
    let mut tx = teacher(state, owner).await?;
    let plan = build(
        state,
        &mut tx,
        owner,
        &input.draft.draft,
        input.draft.mode,
        false,
    )
    .await?;
    if plan.view.preview_revision != input.preview_revision {
        return Err(changed());
    }
    let sizes = counts(&plan.scope);
    let mut rows = BTreeMap::new();
    for person in plan.people {
        let reason = exclusion(&person, &sizes);
        if input.excluded_only && reason.is_none() {
            continue;
        }
        let settings = person
            .profile
            .as_deref()
            .map(sources::settings)
            .transpose()?;
        let row = rows
            .entry(person.student_id)
            .or_insert_with(|| AssignmentMember {
                student_name: person.student_name,
                member_ids: vec![],
                class_ids: vec![],
                reason: reason.map(String::from),
                cefr_level: settings.as_ref().map(|s| s.cefr_level.clone()),
                english_variant: settings.map(|s| s.english_variant),
            });
        row.member_ids.push(person.member_id);
        row.class_ids.push(person.class_id);
    }
    let total = rows.len() as i64;
    let items = rows
        .into_values()
        .skip((input.page - 1) as usize * input.page_size as usize)
        .take(input.page_size as usize)
        .collect();
    Ok(TaskPreviewMembers { total, items })
}

pub(in crate::teacher_classes) async fn publish(
    state: &AppState,
    owner: Uuid,
    input: PublishTaskV2,
) -> Result<ClassTask> {
    let mut tx = teacher(state, owner).await?;
    let hash = hash_json(&("assignment-v2", &input))?;
    let key = input.idempotency_key;
    if let Some(id) = receipt(&mut tx, owner, key, &hash).await? {
        return Ok(reports::summary(&mut tx, id, None).await?.0);
    }
    let d = &input.draft;
    let Assignment {
        view,
        people,
        scope,
    } = build(state, &mut tx, owner, d, PreviewMode::Confirm, true).await?;
    if view.fingerprint.as_ref() != Some(&input.fingerprint) {
        return Err(changed());
    }
    if !view.can_publish
        || (view.excluded > 0 && !input.confirm_partial)
        || !distinct(&input.confirmed_private_class_ids)
        || input
            .confirmed_private_class_ids
            .iter()
            .collect::<BTreeSet<_>>()
            != view
                .required_private_class_ids
                .iter()
                .collect::<BTreeSet<_>>()
    {
        return Err(invalid("请确认实际接收者和各班私密词表授权"));
    }
    verify_recipients(&mut tx, owner, d, &people).await?;
    let id = Uuid::now_v7();
    let target_type = match d.target_type {
        AssignmentTarget::Classes => "classes",
        AssignmentTarget::Members => "members",
    };
    sqlx::query("INSERT INTO class_tasks(id,teacher_id,name,kind,question_type,daily_count,start_date,end_date,question_types,assignment_version,target_type,minimum_counts,assigned_count)
        VALUES($1,$2,$3,$4,'configured',$5,$6,$7,$8,2,$9,$10,$11)")
        .bind(id).bind(owner).bind(d.name.trim()).bind(&d.kind).bind(d.daily_count.map(|n|n as i32))
        .bind(d.start_date).bind(d.end_date).bind(sqlx::types::Json(&d.question_types))
        .bind(target_type).bind(sqlx::types::Json(&d.minimum_counts)).bind(view.participating)
        .execute(&mut *tx).await.map_err(AppError::internal)?;
    let targets: Vec<_> = view
        .classes
        .iter()
        .filter(|c| c.participating > 0)
        .map(|c| c.id)
        .collect();
    sqlx::query("INSERT INTO class_targets(task_id,class_id) SELECT $1,unnest($2::uuid[])")
        .bind(id)
        .bind(targets)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    sources::store(&mut tx, id, &scope).await?;
    distribute_eligible(&mut tx, id, people, &scope).await?;
    record(&mut tx, owner, key, hash, id).await?;
    let result = reports::summary(&mut tx, id, None).await?.0;
    if today(&mut tx).await? != view.business_day {
        return Err(changed());
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result)
}
