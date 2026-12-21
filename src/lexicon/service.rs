use std::{
    collections::{BTreeMap, HashMap},
    time::Duration as StdDuration,
};

use chrono::{Duration, Utc};
use uuid::Uuid;

use crate::lexicon::{
    detection_store::{DetectionStore, DetectionStoreError},
    dto::{
        AdminWordCreator, AdminWordListItemV3, AdminWordListPage, AdminWordListQuery,
        AdminWordListResponse, AdminWordPublicationEnvelope, AdminWordPublicationListResponse,
        AdminWordPublicationV3, AdminWordStats, AdminWordStatus, AdminWordV3, AdminWordV3Envelope,
        DeleteDraftInput, Dialect, DictionaryCoverageStateV2, DraftFormsStepContentV3,
        DraftMeaningsStepContentV3, DraftValidationIssue, EntryDeleteBatchResponse, EntryKind,
        EntryLifecycleBatchInput, EntryLifecycleBatchResponse, EntryLifecycleInput,
        EntryLifecycleTarget, EntryPresentationV3, EntryReferenceKind, EntryReferencePreview,
        EntryReferenceSummary, LexiconSurfaceMatchV2, MatchedEntryContextV2, PersistedWordStep,
        RelatedSearchLegacyResponse, RelatedSearchMatchMode, RelatedSearchQuery,
        RelatedSearchResponse, RelatedSearchV2Response, RelatedWordMatchV3, RelatedWordResultV3,
        RelatedWordSenseV3, RelationReferencePreviewV2, RelationTypeV2,
        SentenceAssociationOriginV2, SentenceAssociationStateV1, SentenceAssociationsStateV2,
        SentenceSourceRangeV1, SourceDialect, StepSaveIntent, SurfaceConfirmationReasonV2,
        SurfaceMatchPageV3, SurfacePolicyNameV2, WordCreationStep, WordDefinitionV3,
        WordEntryKindV3, WordHeadwordsV2, WordRegionalVariantsV3, WordSenseV3,
    },
    impact_store::{ImpactConfirmation, ImpactStore, ImpactStoreError},
    model::{
        DictionaryCandidateRecord, EntryRecord, EntryReferenceRow,
        FormsSurfaceAcknowledgementRecord, ListFilter, NewPublicationSenseReference,
        PublicationReadRecord, PublicationSenseReferenceKind, PublicationTargetContentScope,
        RegionSurfaceRecord, RelatedSearchFilter, ResolvedRelationTargetRecord,
        ResolvedSenseTargetRecord, SenseTargetKey, SentenceDiscoverySurfaceRecord,
    },
    normalization::{
        HeadwordNormalizationError, NormalizedHeadword, normalize_headword, sha256_json,
    },
    repository::{LexiconRepository, LexiconRepositoryError},
    rich_text::canonicalize_meanings,
    surface_policy::{SurfaceCreationPolicy, SurfacePolicyStore, SurfacePolicyStoreError},
    surface_snapshot::{
        CreateSurfaceSnapshot, DEFAULT_SURFACE_PAGE_SIZE, ExpectedSurfaceConfirmation,
        ExpectedSurfaceOwner, SurfaceConfirmationBinding, SurfaceConsumptionCommand,
        SurfaceSnapshotError, SurfaceSnapshotStore, VerifiedSurfaceConfirmation,
        surface_context_digest, surface_owner_bundle_digest,
    },
    validation::{
        ProposedNode, proposed_meaning_nodes, validate_meanings, validate_node_identities,
    },
};

mod annotations;
mod dictionary_suggestions;
mod editing;
mod entry;
pub(super) mod form_senses;
pub(crate) mod grammar_form_links;
mod helpers;
mod inbound_references;
mod lifecycle;
mod publishing;
mod queries;
mod sentence_association;
mod sentence_target_discovery;
pub(crate) mod text_links;
pub(crate) mod v3;
pub(crate) mod v3_publication;
mod v3_surface;

use editing::*;
use entry::*;
use helpers::*;
use publishing::*;

const IMPACT_TTL: StdDuration = StdDuration::from_secs(10 * 60);

#[derive(Debug, thiserror::Error)]
pub enum LexiconServiceError {
    #[error(transparent)]
    Authorization(#[from] crate::error::AppError),
    #[error("invalid field {field}: {message}")]
    InvalidField {
        field: &'static str,
        message: &'static str,
    },
    #[error("unprocessable field {field}: {message}")]
    UnprocessableField {
        field: &'static str,
        message: &'static str,
    },
    #[error("unsupported language")]
    UnsupportedLanguage,
    #[error("unsupported lexicon schema version {0}")]
    UnsupportedSchemaVersion(i16),
    #[error("Smart Lexicon V3 storage or projection capability is disabled")]
    V3StorageUnavailable,
    #[error("detection does not exist")]
    DetectionMismatch,
    #[error("detection expired")]
    DetectionExpired,
    #[error("idempotency key was reused with a different request")]
    IdempotencyConflict,
    #[error("word not found")]
    WordNotFound,
    #[error("sentence not found")]
    SentenceNotFound,
    #[error("sentence associations are not resolved for the current text")]
    SentenceAssociationsUnresolved,
    #[error("publication not found")]
    PublicationNotFound,
    #[error("configured part of speech disappeared")]
    CatalogMismatch,
    #[error("entry annotation conflict")]
    AnnotationConflict(Box<crate::lexicon::dto::EntryAnnotationConflict>),
    #[error("entry revision conflict")]
    RevisionConflict { current_revision: i64 },
    #[error("entry lifecycle revision conflict")]
    LifecycleRevisionConflict { current_lifecycle_revision: i64 },
    #[error("entry is archived")]
    EntryArchived,
    #[error("entry has publication history or inbound references and cannot be deleted")]
    EntryNotDeletable,
    #[error("entry can only be permanently deleted by a super admin")]
    EntryDeleteForbidden,
    #[error("entry editing requires ownership or words.edit_others")]
    EntryEditForbidden,
    #[error("lexicon publication permission or entry ownership required")]
    EntryPublishForbidden,
    #[error("batch publication failed for {entry_id}: {source}")]
    BatchPublicationFailed {
        entry_id: Uuid,
        source: Box<LexiconServiceError>,
    },
    #[error("shared sentence publication failed for {sentence_id}")]
    SentencePublicationFailed {
        sentence_id: Uuid,
        error: Box<crate::error::AppError>,
    },
    #[error("entry annotation can only be edited by its creator")]
    EntryAnnotationForbidden,
    #[error("entry has inbound prebound relations and cannot be deleted")]
    EntryHasInboundPreboundRelations,
    #[error("entry has inbound publication references")]
    EntryHasInboundPublicationRefs(Vec<crate::lexicon::model::InboundSenseReferenceRecord>),
    #[error("entry has active shared sentence annotations and cannot be archived")]
    EntryHasInboundSharedSentenceRefs,
    #[error("entry has unavailable outbound publication references")]
    EntryHasUnavailablePublicationRefs(Vec<crate::lexicon::model::InboundSenseReferenceRecord>),
    #[error("a referenced publication is changing")]
    ReferenceConflict,
    #[error("the write would break inbound references to this entry")]
    InboundReferenceConflict(Vec<crate::lexicon::dto::InboundReferenceV3>),
    #[error("relation prebinding reconciliation fanout exceeds 500 eligible relations")]
    RelationPrebindingFanoutExceeded,
    #[error("a stable V3 node identity changed")]
    StableNodeIdChanged,
    #[error("step is not reachable")]
    StepNotReachable,
    #[error("V3 draft validation failed")]
    ValidationFailedV3(Vec<crate::lexicon::dto::V3DraftValidationIssue>),
    #[error("downstream confirmation is required")]
    DownstreamConfirmationRequired(Vec<Uuid>),
    #[error("V3 surface match acknowledgement is required")]
    SurfaceMatchAcknowledgementRequiredV3(Box<SurfaceMatchPageV3>),
    #[error("V3 surface matches changed")]
    SurfaceMatchesChangedV3(Box<SurfaceMatchPageV3>),
    #[error("surface matches changed and no replacement snapshot is required")]
    SurfaceMatchesChangedWithoutSnapshot,
    #[error("surface confirmation snapshot expired")]
    SurfaceMatchSnapshotExpired,
    #[error("surface policy changed")]
    SurfacePolicyChanged(SurfaceCreationPolicy),
    #[error("multiple active exact headword publications are not enabled for a V3 command")]
    MultipleActiveExactHeadwordPublicationsNotEnabledV3(Box<SurfaceMatchPageV3>),
    #[error("surface snapshot store failed")]
    SurfaceSnapshot(#[source] SurfaceSnapshotError),
    #[error("surface policy store failed")]
    SurfacePolicy(#[source] SurfacePolicyStoreError),
    #[error("detection store failed")]
    DetectionStore(#[source] DetectionStoreError),
    #[error("impact confirmation store failed")]
    ImpactStore(#[source] ImpactStoreError),
    #[error("lexicon repository failed")]
    Repository(#[source] LexiconRepositoryError),
}

fn v3_validation_failed(
    issues: Vec<crate::lexicon::dto::DraftValidationIssue>,
) -> LexiconServiceError {
    LexiconServiceError::ValidationFailedV3(crate::lexicon::v3_contract::v3_issues(&issues))
}

pub struct LexiconService {
    repository: LexiconRepository,
    detections: DetectionStore,
    impacts: ImpactStore,
    surface_snapshots: SurfaceSnapshotStore,
    surface_policies: SurfacePolicyStore,
    related_search_cursor_key: std::sync::Arc<[u8]>,
    pre_a1_supported: bool,
    sentence_formatting_supported: bool,
    voice_versions_supported: bool,
    generated_audio_supported: bool,
    extended_voice_locales_supported: bool,
    voice_models_supported: bool,
    dubbing_supported: bool,
    voice_pool_supported: bool,
    multi_recommendations_supported: bool,
    form_contents_supported: bool,
    multiple_spellings_supported: bool,
}

impl LexiconService {
    pub(crate) fn with_form_contents_support(mut self, supported: bool) -> Self {
        self.form_contents_supported = supported;
        self
    }

    pub(crate) fn with_multiple_spellings_support(mut self, supported: bool) -> Self {
        self.multiple_spellings_supported = supported;
        self
    }

    fn ensure_form_contents_supported(
        &self,
        forms: &DraftFormsStepContentV3,
    ) -> Result<(), LexiconServiceError> {
        if (!self.form_contents_supported && !forms.legacy_readable())
            || (!self.multiple_spellings_supported
                && forms.pos.iter().flat_map(|pos| &pos.forms).any(|form| {
                    matches!(
                        form.regional_variants,
                        WordRegionalVariantsV3::UkUsMany { .. }
                    )
                }))
        {
            return Err(crate::lexicon::shared_forms::upgrade_error().into());
        }
        Ok(())
    }

    fn unsupported_voice_content(&self, value: &serde_json::Value) -> bool {
        (!self.multi_recommendations_supported
            && crate::lexicon::voice_versions::contains_multi_recommendations(value))
            || (!self.voice_pool_supported && crate::lexicon::voice_versions::contains_pool(value))
            || (!self.dubbing_supported && crate::lexicon::voice_versions::contains_dubbing(value))
            || (!self.voice_models_supported
                && crate::lexicon::voice_versions::contains_models(value))
            || (!self.extended_voice_locales_supported
                && crate::lexicon::voice_versions::contains_extended(value))
            || (!self.voice_versions_supported
                && crate::lexicon::voice_versions::contains_versions(value))
            || (!self.generated_audio_supported
                && crate::lexicon::voice_versions::contains_audio(value))
    }

    pub(crate) fn with_multi_recommendations_support(mut self, supported: bool) -> Self {
        self.multi_recommendations_supported = supported;
        self
    }

    pub(crate) fn with_voice_pool_support(mut self, supported: bool) -> Self {
        self.voice_pool_supported = supported;
        self
    }

    pub(crate) fn with_dubbing_support(mut self, supported: bool) -> Self {
        self.dubbing_supported = supported;
        self
    }

    pub(crate) fn with_voice_models_support(mut self, supported: bool) -> Self {
        self.voice_models_supported = supported;
        self
    }

    pub(crate) fn with_extended_voice_locales_support(mut self, supported: bool) -> Self {
        self.extended_voice_locales_supported = supported;
        self
    }

    pub(crate) fn with_generated_audio_support(mut self, supported: bool) -> Self {
        self.generated_audio_supported = supported;
        self
    }

    pub(crate) fn with_voice_versions_support(mut self, supported: bool) -> Self {
        self.voice_versions_supported = supported;
        self
    }

    pub(crate) fn with_pre_a1_support(mut self, supported: bool) -> Self {
        self.pre_a1_supported = supported;
        self
    }

    pub(crate) fn with_sentence_formatting_support(mut self, supported: bool) -> Self {
        self.sentence_formatting_supported = supported;
        self
    }

    pub fn new(
        repository: LexiconRepository,
        detections: DetectionStore,
        impacts: ImpactStore,
        surface_snapshots: SurfaceSnapshotStore,
        surface_policies: SurfacePolicyStore,
        related_search_cursor_key: std::sync::Arc<[u8]>,
    ) -> Self {
        Self {
            repository,
            detections,
            impacts,
            surface_snapshots,
            surface_policies,
            related_search_cursor_key,
            pre_a1_supported: false,
            sentence_formatting_supported: true,
            voice_versions_supported: true,
            generated_audio_supported: true,
            extended_voice_locales_supported: true,
            voice_models_supported: true,
            dubbing_supported: true,
            voice_pool_supported: true,
            multi_recommendations_supported: true,
            form_contents_supported: true,
            multiple_spellings_supported: true,
        }
    }
}

struct CatalogContext {
    sub_part_ids: HashMap<String, Uuid>,
    sub_part_parents: HashMap<String, String>,
}
