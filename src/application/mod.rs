//! Application services: platform-neutral business logic for the web UI.
//!
//! Phase 5: the web layer delegates to these services instead of touching
//! the database, inventory, or filesystem directly. Application code must
//! not import the web framework, the web/native modules, database globals,
//! the inventory type, filesystem/process, or HTTP clients; it depends only
//! on `serde`/`chrono`, the domain [`NovelRecord`](crate::db::NovelRecord), and the platform traits.
//!
//! Modules:
//! - [`aliases`]: novel-target alias resolution shared by the CLI and Worker.
//! - [`download_targets`]: YAML-driven series expansion shared by CLI and Worker.
//! - [`error`]: the application-layer error type (no HTTP status).
//! - [`events`]: application-owned platform ports (`FreezeStore`,
//!   `SiteTimezoneProvider`) plus their no-op defaults.
//! - [`library`]: the novel library list service (search / filter /
//!   pagination / frozen status / new-arrival marker).
//! - [`webui`]: native の `src/web` と Worker の `webui` が共有する Web UI
//!   ヘルパ（入力バリデーション、ソート状態、エラー応答ボディ、表示用小道具）。

pub mod error;
pub mod aliases;
pub mod api_tokens;
pub mod external_api;
pub mod read_api;
pub mod browser_epub;
pub mod authors;
pub mod attribute_tags;
pub mod debug;
pub mod download_targets;
pub mod epub_order;
pub mod events;
pub mod target_lookup;
pub mod convert;
pub mod virtual_book;
pub mod mcp;
pub mod messages;
pub mod site_definitions;
pub mod jobs;
pub mod job_status;
pub mod acquisition_lanes;
pub mod novel_actions;
pub mod novel_settings;
pub mod novel_content;
pub mod novel_access;
pub mod scheduler;
pub mod self_update;
pub mod settings;
pub mod settings_view;
pub mod retry_policy;
pub mod version_compare;
pub mod push_events;
pub mod web_payloads;
pub mod tag_colors;
pub mod favorite_tags;
pub mod tag_sequence;
pub mod web_actions;
pub mod webui;
#[cfg(any(feature = "native-runtime", feature = "worker-runtime"))]
pub mod transfer;
pub use jobs::{
    CheckpointClaim, CheckpointState, ExecutionPhase, JobClaim, JobFailureClass, JobId, JobKind,
    JobLedgerStatus, JobPlan, JobPlanResult, JobQueue, JobRequest, JobService, JobTarget,
    LegacyEnvelopeOutcome, QueuedJob, QueuedJobView, SchedulerCheckpoint, UpdateScanPage,
    WorkerExecutionCheckpoint, WorkerJobEnvelope, WORKER_JOB_ENVELOPE_VERSION, classify_failure,
    decode_legacy_envelope, download_result_line, envelope_bytes, extract_novel_ids,
    job_limits, validate_request_limits, worker_ledger,
};
pub use job_status::{
    ExternalJobService, JobNewSection, JobOutcomeReport, JobProgressView, JobStatusResponse,
    JobsCreateEntry, JobsCreateRequest, JobsCreateResponse, UnifiedJobStatus, JOB_OUTCOME_EVENT,
    parse_create_kind, unified_from_ledger_status, unified_from_native_queue_state,
};
pub use novel_actions::{
    FileDeletionStatus, FreezeMutationStore, FreezeRequest, FreezeResult,
    MemoryFreezeMutationStore, NovelActionService,
    RemoveRequest, RemoveResult, TagAction, TagChangeRequest, TagChangeResult,
};
pub use novel_settings::{
    NovelSettingsPatch, NovelSettingsService, NovelSettingsView, ReplacePattern,
};
pub use novel_content::NovelContentService;
pub use scheduler::{
    AutoUpdatePolicy, AutoUpdateSchedule, AutoUpdateTargets, Schedule,
    ScheduleDecision, SchedulerService,
};
pub use settings::{
    LIVE_WEBUI_CONFIG_NAMES, MemorySettingsStore, SettingEntry, SettingsEffect, SettingsService,
    SettingsStore,
};
pub use web_actions::{
    EmptyWebActionService, WebActionOutput, WebActionService,
};
pub use tag_colors::{MemoryTagColorStore, TagColorService, TagColorStore};
pub use favorite_tags::FavoriteTags;
pub mod library;

pub use api_tokens::{
    ApiToken, ApiTokenChange, ApiTokenService, ApiTokenStore, MemoryApiTokenStore,
};
pub use error::ApplicationError;
pub use events::{
    ApplicationEvent, EmptySiteDefinitionProvider, EmptySiteTimezoneProvider,
    EmptySiteUpdateCapabilityProvider, EventSink, FreezeStore, NoopEventSink,
    SiteDefinitionProvider, SiteTimezone, SiteTimezoneProvider,
    SiteUpdateCapabilityProvider, SystemFreezeStore,
};
pub use self_update::{
    NoopSelfUpdateService, SelfUpdateRequest, SelfUpdateResult, SelfUpdateService,
    SelfUpdateVariant,
};
pub use library::{
    LibraryListRequest, LibraryPage, LibraryService, LibrarySortColumn, LibrarySortOrder,
    NovelSummary,
};


use std::sync::Arc;

/// Dependencies required to compose the application services.
///
/// Keeping the composition input as a named value makes native and Worker
/// roots readable and avoids an argument-count lint without suppressing it.
pub struct AppServiceDependencies {
    pub library: Arc<LibraryService>,
    pub novel_actions: Arc<NovelActionService>,
    pub novel_settings: Arc<NovelSettingsService>,
    pub content: Arc<NovelContentService>,
    pub settings: Arc<SettingsService>,
    pub tag_colors: Arc<TagColorService>,
    pub jobs: Arc<JobService>,
    pub scheduler: Arc<SchedulerService>,
    pub site_definitions: Arc<dyn SiteDefinitionProvider>,
    pub self_update: Arc<dyn SelfUpdateService>,
    pub web_actions: Arc<dyn WebActionService>,
    /// バーチャル小説の所属 (外部 API と MCP が使う)。
    pub virtual_novels: Arc<dyn external_api::VirtualNovelDirectory>,
    /// 外部 API の Bearer トークン。
    pub api_tokens: Arc<dyn ApiTokenStore>,
}

/// Composition root for platform-neutral application use cases.
///
/// Native and Worker entrypoints construct this once with their adapters;
pub struct AppServices {
    pub library: Arc<LibraryService>,
    pub novel_actions: Arc<NovelActionService>,
    pub novel_settings: Arc<NovelSettingsService>,
    pub content: Arc<NovelContentService>,
    pub settings: Arc<SettingsService>,
    pub tag_colors: Arc<TagColorService>,
    pub jobs: Arc<JobService>,
    pub scheduler: Arc<SchedulerService>,
    pub site_definitions: Arc<dyn SiteDefinitionProvider>,
    pub self_update: Arc<dyn SelfUpdateService>,
    pub web_actions: Arc<dyn WebActionService>,
    /// 外部公開 API (読み取り専用) と、その上に載る MCP。
    pub external_api: external_api::ExternalApiService,
    /// 外部 API の Bearer トークン管理。
    pub api_tokens: ApiTokenService,
}

impl AppServices {
    pub fn new(deps: AppServiceDependencies) -> Self {
        let api_tokens = ApiTokenService::new(deps.api_tokens);
        let external_api = external_api::ExternalApiService::new(
            deps.library.clone(),
            deps.content.clone(),
            deps.settings.clone(),
            deps.virtual_novels.clone(),
            api_tokens.clone(),
        );
        Self {
            library: deps.library,
            novel_actions: deps.novel_actions,
            novel_settings: deps.novel_settings,
            content: deps.content,
            settings: deps.settings,
            tag_colors: deps.tag_colors,
            jobs: deps.jobs,
            scheduler: deps.scheduler,
            site_definitions: deps.site_definitions,
            self_update: deps.self_update,
            web_actions: deps.web_actions,
            external_api,
            api_tokens,
        }
    }
}