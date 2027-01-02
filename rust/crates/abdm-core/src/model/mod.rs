//! The engine's data types: what is saved, what callers pass in and what they get back.

mod download;
mod queue;
mod request;
mod settings;
mod snapshot;
mod week;

pub use download::{DownloadId, DownloadItem, DownloadKind, DownloadStatus, Interrupted, Part, StreamProgress};
pub use queue::{MAIN_QUEUE_ID, Queue, QueueId, Schedule};
pub use request::{DuplicateInfo, NewAddress, NewDownload, ProbeInfo};
pub use settings::{
    Animations, AppBehavior, Category, DEFAULT_UPDATE_REPO, ExtractSettings, IntegrationSettings, MAX_CONNECTIONS, MAX_SPEED_RULES,
    MediaSettings, ProxyMode, ProxySettings, Settings, SpeedRule, Theme, UpdateSettings,
};
pub use snapshot::{Activity, DownloadSnapshot, Failure, PartProgress, SegmentProgress, SpeedLimitNow};
pub use week::Weekdays;
