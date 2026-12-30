//! Cooker sidecar 的本机控制客户端。
//!
//! 只负责协议、discovery 与进程拉起；不依赖 GPUI / desktop，方便单测与后台调用。

pub mod client;
pub mod discovery;
pub mod model;
pub mod runtime;
pub mod sidecar;

pub use client::{ControlClient, JobEntry, JobEvents, JobList, JobStatus};
pub use discovery::Discovery;
pub use model::{
    AdbDevice, Binding, Catalog, CatalogEntry, DeviceList, DeviceRef, FastbootDevice, FlashScope,
    Status, TtyId, UsbPort, serial_prefix, target_matches,
};
pub use runtime::{Command, Event, Runtime};
