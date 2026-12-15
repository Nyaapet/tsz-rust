//! Assemble local dependencies before any migrations. Preflight and normal startup
//! must use the same constructors, including settings read outside Config.
use crate::{
    config::Config,
    learning_tasks::{handwriting::InkRecognizer, translation::Reviewer},
    platform::storage::StorageRegistry,
    question_bank::worker::AgentConfig,
    speech::{SpeechProvider, follow_along::FollowAlongSpeech},
};
use std::sync::Arc;

pub(crate) struct Services {
    pub storage: StorageRegistry,
    pub speech: Option<Arc<dyn SpeechProvider>>,
    pub follow_along: Option<Arc<FollowAlongSpeech>>,
    pub handwriting: Option<Arc<InkRecognizer>>,
    pub agent: Option<Arc<AgentConfig>>,
    pub reviewer: Option<Arc<Reviewer>>,
}

// Keep the source for startup diagnostics. Only the fixed section name may
// cross the boundary to the deployment controller.
#[derive(Debug, thiserror::Error)]
#[error("invalid {section} configuration")]
pub(crate) struct SetupError {
    pub section: &'static str,
    #[source]
    source: anyhow::Error,
}

fn section<E: Into<anyhow::Error>>(section: &'static str) -> impl FnOnce(E) -> SetupError {
    move |error| SetupError {
        section,
        source: error.into(),
    }
}

impl Services {
    pub fn prepare(config: &Config) -> Result<Self, SetupError> {
        let storage = match &config.test_resources {
            Some(test) => test.registry(None).map_err(section("storage"))?,
            None => config
                .object_storage
                .build_registry()
                .map_err(section("storage"))?,
        };
        let (speech, follow_along) = match &config.azure_speech {
            Some(azure) => (
                Some(Arc::new(azure.build_provider().map_err(section("speech"))?)
                    as Arc<dyn SpeechProvider>),
                Some(Arc::new(
                    azure.build_follow_along().map_err(section("speech"))?,
                )),
            ),
            None => (None, None),
        };
        Ok(Self {
            storage,
            speech,
            follow_along,
            handwriting: InkRecognizer::from_env()
                .map_err(section("handwriting"))?
                .map(Arc::new),
            agent: AgentConfig::from_env().map_err(section("vocabulary_agent"))?,
            reviewer: Reviewer::from_env().map_err(section("translation_review"))?,
        })
    }
}

/// No database connections, migrations, network calls, listeners or workers.
pub fn check_config() -> Result<(), &'static str> {
    let config = crate::config::load_config().map_err(|_| "config")?;
    Services::prepare(&config).map(drop).map_err(|e| e.section)
}
