mod assignment_pool;
mod common;
pub mod handler;
mod join;
pub mod model;
pub(crate) mod practice;
mod publish;
mod reading;
pub(crate) mod remedies;
mod reports;
mod service;
mod sources;
mod student;
mod suggestions;
pub(crate) mod translation;

use crate::state::AppState;
use axum::{
    Router,
    routing::{delete, get, post},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(remedies::router())
        .route("/api/v1/me/classes/joined", get(handler::joined_classes))
        .route("/api/v1/me/classes/{class_id}", get(handler::student_class))
        .route(
            "/api/v1/me/classes/{class_id}/tasks",
            get(handler::student_class_tasks),
        )
        .route(
            "/api/v1/me/classes/{class_id}/tasks/{task_id}",
            get(handler::student_class_task),
        )
        .route(
            "/api/v1/me/classes/{class_id}/wordlists",
            get(handler::student_class_sources),
        )
        .route(
            "/api/v1/me/classes/{class_id}/wordlists/{wordlist_id}",
            get(handler::student_class_reading),
        )
        .route(
            "/api/v1/me/classes/{class_id}/wordlists/{wordlist_id}/items",
            get(handler::student_source_items),
        )
        .route(
            "/api/v1/me/classes/{class_id}/members",
            get(handler::student_class_members),
        )
        .route(
            "/api/v1/me/classes/{class_id}/leave",
            post(handler::leave_class),
        )
        .layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async move {
                response.headers_mut().insert(
                    axum::http::header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("private, no-store"),
                );
                response
            },
        ))
        .route(
            "/api/v1/teacher/classes/wordlist-selection",
            post(handler::wordlist_selection),
        )
        .route(
            "/api/v1/teacher/classes/wordlist-matches",
            post(handler::wordlist_matches),
        )
        .route("/api/v1/me/classes/lookup", get(handler::lookup))
        .route("/api/v1/me/classes/applications", post(handler::apply))
        .route("/api/v1/me/classes", get(handler::mine))
        .route(
            "/api/v1/teacher/classes/{id}/applications",
            get(handler::applications),
        )
        .route(
            "/api/v1/teacher/classes/{id}/applications/{request_id}",
            post(handler::review),
        )
        .route(
            "/api/v1/teacher/classes/{id}/members",
            get(handler::members),
        )
        .route(
            "/api/v1/teacher/classes/{id}/members/{member_id}",
            delete(handler::remove).get(handler::study),
        )
        .route(
            "/api/v1/teacher/classes/{id}/wordlists",
            get(handler::sources).put(handler::save_sources),
        )
        .route(
            "/api/v1/teacher/classes/{id}/wordlists/{wordlist_id}",
            get(handler::source),
        )
        .route(
            "/api/v1/teacher/classes/{id}/wordlists/{wordlist_id}/items",
            get(handler::source_items),
        )
        .route(
            "/api/v1/teacher/classes/{id}/wordlists/preview",
            post(handler::preview_sources),
        )
        .route(
            "/api/v1/teacher/tasks",
            get(handler::tasks).post(handler::publish),
        )
        .route(
            "/api/v1/teacher/task-question-types",
            get(handler::task_question_types),
        )
        .route("/api/v1/teacher/tasks/{id}", get(handler::task))
        .route("/api/v1/teacher/tasks/{id}/end", post(handler::end_task))
        .route("/api/v1/teacher/tasks/preview", post(handler::preview_task))
        .route(
            "/api/v1/teacher/tasks/preview/members",
            post(handler::preview_members),
        )
        .route("/api/v1/me/class-tasks", get(handler::work))
        .route("/api/v1/me/class-tasks/{id}/next", get(handler::next))
        .route("/api/v1/me/class-tasks/{id}/answers", post(handler::answer))
        .route(
            "/api/v1/me/class-tasks/{work_id}/questions/{question_id}/translation",
            get(translation::get).post(translation::submit),
        )
        .route(
            "/api/v1/teacher/classes",
            get(handler::classes).post(handler::create_class),
        )
        .route(
            "/api/v1/teacher/classes/name-suggestions",
            get(handler::name_suggestions),
        )
        .route(
            "/api/v1/teacher/classes/{id}",
            get(handler::class_detail).patch(handler::update_class_campus),
        )
}
