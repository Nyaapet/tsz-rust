use std::{fs, path::Path};

use tsz_rust::{lexicon_next::assistant_contract::EntryAssistantContract, openapi::ApiDoc};
use utoipa::OpenApi;

fn main() {
    tsz_rust::safe_log::init();
    if std::env::args().nth(1).as_deref() == Some("--entry-assistant-contract") {
        serde_json::to_writer(std::io::stdout().lock(), &EntryAssistantContract::openapi())
            .expect("entry assistant contract should serialize");
        return;
    }
    let output = Path::new("docs/openapi.json");
    let json = serde_json::to_string(&ApiDoc::openapi()).expect("OpenAPI spec should serialize");
    fs::write(output, json).expect("OpenAPI spec should be written");
}
