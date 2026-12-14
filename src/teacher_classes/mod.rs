mod common;
pub mod handler;
mod join;
pub mod model;
mod practice;
mod publish;
mod reports;
mod service;
mod sources;

use crate::state::AppState;
use axum::{
    Router,
    routing::{delete, get, patch, post},
};

pub fn router() -> Router<AppState> {
    Router::new()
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
            "/api/v1/teacher/classes/{id}/wordlists/preview",
            post(handler::preview_sources),
        )
        .route(
            "/api/v1/teacher/tasks",
            get(handler::tasks).post(handler::publish),
        )
        .route("/api/v1/teacher/tasks/{id}", get(handler::task))
        .route("/api/v1/teacher/tasks/preview", post(handler::preview_task))
        .route("/api/v1/me/class-tasks", get(handler::work))
        .route("/api/v1/me/class-tasks/{id}/next", get(handler::next))
        .route("/api/v1/me/class-tasks/{id}/answers", post(handler::answer))
        .route(
            "/api/v1/admin/campuses",
            get(handler::admin_campuses).post(handler::add_campus),
        )
        .route("/api/v1/admin/campuses/{id}", patch(handler::edit_campus))
        .route("/api/v1/teacher/campuses", get(handler::search_campuses))
        .route(
            "/api/v1/teacher/classes",
            get(handler::classes).post(handler::create_class),
        )
        .route("/api/v1/teacher/classes/{id}", get(handler::class_detail))
}
