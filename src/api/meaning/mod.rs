//! The negotiated API uses “meaning”. Persisted snapshots, idempotency data and
//! existing clients use the original DTO vocabulary. Keep that boundary explicit.
mod agent;
mod json;
mod rules;
mod schema;
mod transport;

pub(crate) use agent::{agent_request, agent_response};
pub(crate) use transport::{HEADER, extract, negotiate, negotiated};

pub(crate) fn public_name(name: &str) -> String {
    name.replace("Sense", "Meaning").replace("sense", "meaning")
}

pub(crate) use schema::PublicContract;

#[cfg(test)]
mod tests;
