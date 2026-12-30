use serde::{Deserialize, Serialize};

/// 串口会话的观测信息：端口名 + USB 桥信息。
///
/// 只用于创建绑定和界面比对；绑定的身份是 [`Binding::id`]。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtyId {
    pub port_name: String,
    #[serde(default)]
    pub usb_serial: Option<String>,
    #[serde(default)]
    pub vid: Option<u16>,
    #[serde(default)]
    pub pid: Option<u16>,
}

impl TtyId {
    pub fn key(&self) -> String {
        format!(
            "{}|{}|{}:{}",
            self.port_name,
            self.usb_serial.clone().unwrap_or_default(),
            self.vid.unwrap_or(0),
            self.pid.unwrap_or(0)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRef {
    /// `adb` 或 `fastboot`。
    pub kind: String,
    #[serde(default)]
    pub serial: String,
    /// 稳定的 USB 拓扑口，如 `3-2.1`；fastboot 旧版本可能为空。
    #[serde(default)]
    pub usb_port: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    /// 持久身份；端口名变化后靠它确认/解绑。
    pub id: String,
    pub tty: TtyId,
    pub device: DeviceRef,
    /// 板端 chipid（8 hex）；None 表示板身份只能按 serial/USB 口校验。
    #[serde(default)]
    pub chipid: Option<String>,
    #[serde(default)]
    pub created: u64,
    #[serde(default)]
    pub updated: u64,
    /// `online` / `offline` / `mismatch`，由 sidecar 按当前枚举现算。
    #[serde(default)]
    pub device_state: String,
    /// 当前在线模式：`adb` / `fastboot`；离线或换板时为空。
    #[serde(default)]
    pub mode: String,
    /// sidecar 当前解析到的设备 serial（可能与绑定时的不同，按口跟随）。
    #[serde(default)]
    pub resolved_serial: Option<String>,
    /// `chipid` 或 `weak`。
    #[serde(default)]
    pub identity: String,
    #[serde(default)]
    pub capabilities: Option<FlashCapabilities>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashCapabilities {
    pub partitions: bool,
    pub whole_image: bool,
    pub whole_image_disabled_reason: Option<String>,
}

impl Binding {
    pub fn resolved_device(&self) -> Option<DeviceRef> {
        Some(DeviceRef {
            kind: self.mode.clone(),
            serial: self.resolved_serial.clone()?,
            usb_port: self.device.usb_port.clone(),
        })
    }

    pub fn supports_whole_image(&self) -> bool {
        self.device_state == "online" && self.capabilities.as_ref()
            .map_or(self.device.kind == "fastboot" && self.mode == "fastboot", |value| value.whole_image)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub key: String,
    pub board: String,
    pub workspace: String,
    pub partition: String,
    pub path: String,
    pub size: u64,
    pub mtd: u32,
    pub offset_kb: u64,
    pub capacity_kb: u64,
    #[serde(default)]
    pub blake3: String,
    /// 这块分区最近一次变化对应的发布序号；0 表示从未变过。
    #[serde(default)]
    pub changed_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    pub board: String,
    pub workspace: String,
    pub project: String,
    /// 板级设备前缀；空表示未知。
    #[serde(default)]
    pub target: String,
    /// 发布身份，烧录时必须带上。
    #[serde(default)]
    pub id: String,
    pub updated: u64,
    /// 服务端登记序号与接收时间；列表按 seq 倒序。
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub published: u64,
    /// 最近一次布局变化的发布序号。
    #[serde(default)]
    pub layout_seq: u64,
    pub entries: Vec<CatalogEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    #[serde(default)]
    pub usb_port: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FastbootDevice {
    pub serial: String,
    #[serde(default)]
    pub usb_port: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbPort {
    pub port: String,
    pub vid: u16,
    pub pid: u16,
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default)]
    pub product: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceList {
    #[serde(default)]
    pub adb: Vec<AdbDevice>,
    #[serde(default)]
    pub fastboot: Vec<FastbootDevice>,
    #[serde(default)]
    pub usb: Vec<UsbPort>,
    #[serde(default)]
    pub usb_supported: bool,
    /// bootrom（等救砖）与 burner（已托起）设备；只在 Linux sidecar 上有。
    #[serde(default)]
    pub bootrom: Vec<BootromDevice>,
    #[serde(default)]
    pub bootrom_supported: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootromDevice {
    /// 芯片/BootROM 回的身份串（BootROM 是芯片名，burner 是 PRJ）。
    #[serde(default)]
    pub cpu_info: String,
    /// `bus 3 dev 104` 这种，给人对着 lsusb 看。
    #[serde(default)]
    pub locate: String,
    /// "bootrom" 或 "burner"。
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub protocol: u32,
    pub agent: String,
    /// 本进程实例；变了说明 sidecar 重启过。
    #[serde(default)]
    pub instance: String,
    pub connected: bool,
    pub server: String,
    pub name: String,
    pub bindings: usize,
    #[serde(default)]
    pub jobs: usize,
    pub busy: bool,
}

/// serial 去掉尾部 `-<8 hex>` 后的板级前缀；不是这个形状返回 None。
pub fn serial_prefix(serial: &str) -> Option<&str> {
    let (prefix, last) = serial.rsplit_once('-')?;
    (!prefix.is_empty()
        && last.len() == 8
        && last.chars().all(|ch| ch.is_ascii_hexdigit()))
    .then_some(prefix)
}

/// 目录 target 与设备 serial 是否匹配。无法从 serial 判断时不隐藏（交给烧录前的校验）。
pub fn target_matches(target: &str, serial: &str) -> bool {
    if target.is_empty() {
        return true;
    }
    let Some(observed) = serial_prefix(serial) else {
        return true;
    };
    target == observed
        || observed.ends_with(&format!("-{target}"))
        || target.ends_with(&format!("-{observed}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlashScope {
    All,
    /// 点名的分区；任一键不在目录里整单失败。
    Keys(Vec<String>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tty_key_is_stable() {
        let tty = TtyId {
            port_name: "/dev/ttyACM0".into(),
            usb_serial: Some("BRIDGE".into()),
            vid: Some(0x1d6b),
            pid: Some(0x0104),
        };
        assert_eq!(tty.key(), "/dev/ttyACM0|BRIDGE|7531:260");
        let same = tty.clone();
        assert_eq!(tty.key(), same.key());
    }

    #[test]
    fn catalog_deserializes_with_publication_id() {
        let text = r#"{
            "board":"altas","workspace":"prj009","project":"altas",
            "target":"prj009-altas","id":"0123456789abcdef0123456789abcdef","updated":42,
            "entries":[{"key":"prj009/altas/tag","board":"altas","workspace":"prj009",
            "partition":"tag","path":"/x/tag.bin","size":10,"mtd":1,
            "offset_kb":256,"capacity_kb":512,"blake3":"abc"}]
        }"#;
        let catalog: Catalog = serde_json::from_str(text).unwrap();
        assert_eq!(catalog.entries[0].mtd, 1);
        assert_eq!(catalog.id.len(), 32);
        assert_eq!(catalog.target, "prj009-altas");
    }

    #[test]
    fn target_matches_board_prefix() {
        assert!(target_matches(
            "prj009-altas",
            "prj009vn-prj009-altas-222357f7"
        ));
        assert!(target_matches("prj009-altas", "prj009-altas-222357f7"));
        assert!(!target_matches("prj009-altas", "prj009-altas2-222357f7"));
        // 板级前缀无法判断时不隐藏，交给烧录前的校验。
        assert!(target_matches("prj009-altas", "0123456789abcdef"));
        assert!(target_matches("", "anything"));
    }

    #[test]
    fn binding_view_deserializes() {
        let text = r#"{"id":"b1","tty":{"port_name":"/dev/ttyACM0"},
            "device":{"kind":"adb","serial":"prj009-altas-222357f7"},
            "chipid":"222357f7","device_state":"online","identity":"chipid"}"#;
        let binding: Binding = serde_json::from_str(text).unwrap();
        assert_eq!(binding.id, "b1");
        assert_eq!(binding.chipid.as_deref(), Some("222357f7"));
        assert_eq!(binding.identity, "chipid");
    }
}
