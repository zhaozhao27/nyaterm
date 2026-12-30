use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use serde::Deserialize;

/// 控制协议版本，必须与 sidecar 的 `CONTROL_VERSION` 一致。
pub const VERSION: u32 = 4;

/// 向后兼容下限：`>= MIN_SUPPORTED` 的 agent 都能用，新版本只加字段不删旧字段。
pub const MIN_SUPPORTED: u32 = 4;

/// sidecar 写到用户数据目录下的 `cooker-agent/control.json`。
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct Discovery {
    pub version: u32,
    pub host: String,
    pub port: u16,
    pub token: String,
    pub pid: u32,
    /// sidecar 进程实例；变了说明重启过。
    #[serde(default)]
    pub instance: String,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub started: u64,
    #[serde(default)]
    pub agent_version: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub target: String,
    /// agent 支持的 op 列表；缺省表示只支持本版本等价集合。
    #[serde(default)]
    pub ops: Vec<String>,
    #[serde(default)]
    pub proto_min: Option<u32>,
    #[serde(default)]
    pub proto_max: Option<u32>,
}

impl fmt::Debug for Discovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Discovery")
            .field("version", &self.version)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl Discovery {
    pub(crate) fn loopback_addr(&self) -> Option<SocketAddr> {
        let host = self
            .host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(&self.host);
        let ip: IpAddr = host.parse().ok()?;
        (ip.is_loopback() && self.port != 0).then(|| SocketAddr::new(ip, self.port))
    }

    /// 宿主协议版本是否在 agent 声明的区间内；老 agent 没有区间，返回 false。
    pub fn negotiated(&self) -> bool {
        match (self.proto_min, self.proto_max) {
            (Some(min), Some(max)) => VERSION >= min && VERSION <= max,
            _ => false,
        }
    }

    /// 与宿主的整体兼容判断：声明了区间只认区间，没有区间才回退到最低版本。
    pub fn compatible(&self) -> bool {
        match (self.proto_min, self.proto_max) {
            (Some(_), Some(_)) => self.negotiated(),
            _ => self.version >= MIN_SUPPORTED,
        }
    }

    /// 能力协商：agent 声明了 ops 就按它判断，没声明就按版本信任。
    pub fn supports_op(&self, op: &str) -> bool {
        self.ops.is_empty() || self.ops.iter().any(|item| item == op)
    }
}

pub fn path() -> Option<PathBuf> {
    Some(data_local_dir()?.join("cooker-agent").join("control.json"))
}

pub fn read() -> Option<Discovery> {
    let text = std::fs::read_to_string(path()?).ok()?;
    serde_json::from_str(&text).ok()
}

/// 与 sidecar（`dirs::data_local_dir`）一致：Windows 用 LOCALAPPDATA，
/// Linux 用 XDG_DATA_HOME 或 ~/.local/share。
pub fn data_local_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::Discovery;

    #[test]
    fn discovery_accepts_only_loopback_and_redacts_token() {
        let mut discovery: Discovery = serde_json::from_str(
            r#"{"version":4,"host":"127.0.0.1","port":4321,"token":"example-secret","pid":7}"#,
        )
        .unwrap();
        assert!(discovery.loopback_addr().is_some());
        discovery.host = "[::1]".into();
        assert!(discovery.loopback_addr().is_some());
        discovery.host = "192.0.2.1".into();
        assert!(discovery.loopback_addr().is_none());
        assert!(!format!("{discovery:?}").contains("example-secret"));
    }

    #[test]
    fn parses_legacy_discovery_without_negotiation() {
        let text = r#"{"version":2,"host":"127.0.0.1","port":1,"token":"t","pid":1,"instance":"i","agent":"a","started":2}"#;
        let discovery: Discovery = serde_json::from_str(text).unwrap();
        assert!(!discovery.negotiated());
        assert!(discovery.supports_op("devices"));
        assert!(discovery.proto_min.is_none());
    }

    #[test]
    fn negotiates_agent_version_range() {
        let text = r#"{"version":4,"host":"h","port":1,"token":"t","pid":1,"agent":"a","started":2,
            "agent_version":"0.3.0","platform":"windows","target":"x86_64-windows",
            "ops":["status","devices","flash"],"proto_min":4,"proto_max":5}"#;
        let discovery: Discovery = serde_json::from_str(text).unwrap();
        assert!(discovery.negotiated());
        assert!(discovery.supports_op("flash"));
        assert!(!discovery.supports_op("shutdown"));
        let future = text.replace("\"proto_min\":4", "\"proto_min\":99");
        let discovery: Discovery = serde_json::from_str(&future).unwrap();
        assert!(!discovery.negotiated());
    }

    #[test]
    fn declared_range_overrides_legacy_version_floor() {
        // 版本号高但区间不含宿主时必须拒绝，避免 "version>=MIN 就放行" 的误判。
        let text = r#"{"version":5,"host":"h","port":1,"token":"t","pid":1,"agent":"a","started":2,"proto_min":5,"proto_max":5}"#;
        let discovery: Discovery = serde_json::from_str(text).unwrap();
        assert!(!discovery.compatible());
        let legacy = r#"{"version":4,"host":"h","port":1,"token":"t","pid":1,"agent":"a","started":2}"#;
        let discovery: Discovery = serde_json::from_str(legacy).unwrap();
        assert!(discovery.compatible());
    }

    #[test]
    fn ignores_unknown_discovery_fields() {
        let text = r#"{"version":4,"host":"h","port":1,"token":"t","pid":1,"agent":"a","started":2,"future_field":{"x":1}}"#;
        assert!(serde_json::from_str::<Discovery>(text).is_ok());
    }

    #[test]
    fn parses_discovery() {
        let text = r#"{"version":2,"host":"127.0.0.1","port":4321,"token":"abc","pid":7,"instance":"i1","agent":"pc","started":9}"#;
        let discovery: Discovery = serde_json::from_str(text).unwrap();
        assert_eq!(discovery.port, 4321);
        assert_eq!(discovery.token, "abc");
        assert_eq!(discovery.instance, "i1");
    }
}
