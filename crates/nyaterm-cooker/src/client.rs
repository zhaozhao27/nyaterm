use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::discovery::Discovery;
use crate::model::{Binding, Catalog, DeviceList, DeviceRef, FlashScope, Status, TtyId};

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct JobEntry {
    pub key: String,
    pub partition: String,
    pub mtd: u32,
    pub offset_kb: u64,
    pub capacity_kb: u64,
    pub size: u64,
    #[serde(default)]
    pub blake3: String,
    #[serde(default)]
    pub changed_seq: u64,
    pub state: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct JobStatus {
    pub id: u64,
    #[serde(default)]
    pub instance: String,
    pub state: String,
    #[serde(default)]
    pub current: Option<String>,
    /// 已写入日志的条数（下一条日志的序号）。
    #[serde(default)]
    pub lines: u64,
    /// 最早还保留的日志序号；`lines` 大于它说明中间有丢弃。
    #[serde(default)]
    pub base: u64,
    #[serde(default)]
    pub error: Option<String>,
    pub device: DeviceRef,
    #[serde(default)]
    pub chipid: Option<String>,
    #[serde(default)]
    pub catalog: String,
    #[serde(default)]
    pub binding: String,
    #[serde(default)]
    pub client_key: String,
    /// 提交时的范围：全量或点名的分区键。
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub writes: bool,
    #[serde(default)]
    pub stop_requested: bool,
    #[serde(default)]
    pub progress: JobProgress,
    #[serde(default)]
    pub entries: Vec<JobEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct JobProgress {
    pub phase: String,
    pub downloaded: u64,
    pub download_total: u64,
    pub disposition: Option<String>,
}

#[derive(Debug)]
pub(crate) struct AgentRejection(String);

impl std::fmt::Display for AgentRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AgentRejection {}

impl JobStatus {
    pub fn finished(&self) -> bool {
        matches!(
            self.state.as_str(),
            "done" | "failed" | "stopped" | "unknown"
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct JobEvents {
    #[serde(default)]
    pub lines: Vec<String>,
    #[serde(default)]
    pub base: u64,
    pub next: u64,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct JobList {
    #[serde(default)]
    pub instance: String,
    #[serde(default)]
    pub pruned_before: u64,
    #[serde(default)]
    pub jobs: Vec<JobStatus>,
}

pub struct ControlClient {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    token: String,
    next_id: u64,
    discovery: Discovery,
}

impl ControlClient {
    pub fn connect(discovery: &Discovery) -> Result<Self> {
        // 冷启动时 sidecar 可能是本机残留的旧版本：discovery 里的版本不对就直接拒绝。
        ensure!(
            discovery.compatible(),
            "cooker-agent 协议版本 {}/{:?}-{:?} 与宿主 {} 不兼容；请重启 nyaterm 让它拉起新 sidecar",
            discovery.version,
            discovery.proto_min,
            discovery.proto_max,
            crate::discovery::VERSION
        );
        let addr = discovery
            .loopback_addr()
            .context("cooker-agent 控制地址必须是本机回环地址")?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .with_context(|| format!("连接 cooker-agent 控制端口 {addr} 失败"))?;
        stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(30))).ok();
        Ok(Self {
            writer: stream.try_clone()?,
            reader: BufReader::new(stream),
            token: discovery.token.clone(),
            next_id: 1,
            discovery: discovery.clone(),
        })
    }

    pub fn set_long_wait(&self, long: bool) -> std::io::Result<()> {
        let timeout = if long {
            None
        } else {
            Some(Duration::from_secs(30))
        };
        self.reader.get_ref().set_read_timeout(timeout)
    }

    pub fn call(&mut self, op: &str, params: Value) -> Result<Value> {
        let id = self.send(op, params)?;
        loop {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                bail!("cooker-agent 控制连接已关闭");
            }
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("event").is_some() {
                continue;
            }
            if message["id"] != json!(id) {
                continue;
            }
            if message["ok"] == json!(true) {
                return Ok(message["data"].clone());
            }
            let text = message["error"]
                .as_str()
                .unwrap_or("cooker-agent 返回未知错误");
            let detail = message["error_code"].as_str()
                .map_or_else(|| text.to_string(), |code| format!("{text}（{code}）"));
            return Err(AgentRejection(detail).into());
        }
    }

    fn send(&mut self, op: &str, params: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        let mut object = match params {
            Value::Object(object) => object,
            Value::Null => serde_json::Map::new(),
            _ => bail!("{op} 的参数必须是对象"),
        };
        object.insert("id".into(), json!(id));
        object.insert("token".into(), json!(self.token));
        object.insert("op".into(), json!(op));
        writeln!(self.writer, "{}", Value::Object(object))?;
        self.writer.flush()?;
        Ok(id)
    }

    pub fn status(&mut self) -> Result<Status> {
        Ok(serde_json::from_value(self.call("status", json!({}))?)?)
    }

    pub fn devices(&mut self) -> Result<DeviceList> {
        Ok(serde_json::from_value(self.call("devices", json!({}))?)?)
    }

    pub fn catalog(&mut self) -> Result<Vec<Catalog>> {
        let op = if self.discovery.ops.iter().any(|op| op == "catalog_releases") {
            "catalog_releases"
        } else {
            "catalog"
        };
        Ok(serde_json::from_value(self.call(op, json!({}))?)?)
    }

    /// 显式扫一次 bootrom/burner（会短暂占用设备接口）。
    pub fn scan_bootrom(&mut self) -> Result<()> {
        self.call("scan_bootrom", json!({}))?;
        Ok(())
    }

    pub fn bindings(&mut self) -> Result<Vec<Binding>> {
        Ok(serde_json::from_value(self.call("bindings", json!({}))?)?)
    }

    /// 新建设备绑定，返回绑定 id。设备已在别的 tty 上时传旧绑定 id 抢占。
    pub fn bind(
        &mut self,
        tty: &TtyId,
        device: &DeviceRef,
        replace: Option<&str>,
    ) -> Result<String> {
        let data = self.call("bind", json!({"tty": tty, "device": device, "replace": replace}))?;
        data["binding"]
            .as_str()
            .map(str::to_string)
            .context("sidecar 没有返回绑定 id")
    }

    /// 把已有绑定确认到当前 tty（端口名变化后用）。
    pub fn confirm(&mut self, binding: &str, tty: &TtyId) -> Result<()> {
        self.call("bind", json!({"binding": binding, "tty": tty}))?;
        Ok(())
    }

    pub fn unbind(&mut self, binding: &str) -> Result<()> {
        self.call("unbind", json!({"binding": binding}))?;
        Ok(())
    }

    pub fn configure(&mut self, server: &str, token: &str) -> Result<()> {
        self.call(
            "configure",
            json!({"server": server, "config_token": token}),
        )?;
        Ok(())
    }

    pub fn stop_job(&mut self, job: u64) -> Result<()> {
        self.call("stop", json!({"job": job}))?;
        Ok(())
    }

    /// 用户级常驻：`status` / `install` / `uninstall`。
    pub fn service(&mut self, action: &str) -> Result<Value> {
        self.call("service", json!({"action": action}))
    }

    pub fn shutdown(&mut self) -> Result<()> {
        self.call("shutdown", json!({}))?;
        Ok(())
    }

    /// 提交烧录作业，立即返回 job id；日志与结果用 `job_events` / `job_status` 查询。
    ///
    /// `catalog` 是发布 ID，取自 [`Self::catalog`]；缺了 sidecar 会拒绝。
    pub(crate) fn preview_flash(
        &mut self,
        request: &crate::runtime::FlashRequest,
    ) -> Result<crate::runtime::FlashPreview> {
        let mut params = json!({
            "binding": request.binding, "expected_device": request.device,
            "catalog": request.catalog, "allow_unverified": request.allow_unverified,
        });
        match &request.scope {
            FlashScope::Keys(keys) => params["keys"] = json!(keys),
            FlashScope::All => params["all"] = json!(true),
        }
        Ok(serde_json::from_value(self.call("flash_preview", params)?)?)
    }

    pub(crate) fn submission_instance(&self) -> &str {
        &self.discovery.instance
    }

    pub(crate) fn submit_flash(
        &mut self,
        binding: &str,
        expected_device: &DeviceRef,
        scope: &FlashScope,
        catalog: &str,
        client_key: &str,
        allow_unverified: bool,
    ) -> Result<u64> {
        let mut params = json!({
            "binding": binding, "expected_device": expected_device, "catalog": catalog,
            "client_key": client_key, "allow_unverified": allow_unverified,
        });
        match scope {
            FlashScope::Keys(keys) => params["keys"] = json!(keys),
            FlashScope::All => params["all"] = json!(true),
        }
        let data = self.call("flash", params)?;
        data["job"].as_u64().context("sidecar 没有返回 job id")
    }

    pub fn start_flash(
        &mut self,
        binding: &str,
        scope: &FlashScope,
        catalog: &str,
        client_key: Option<&str>,
        allow_unverified: bool,
    ) -> Result<u64> {
        let mut params = json!({
            "binding": binding,
            "catalog": catalog,
            "client_key": client_key,
            "allow_unverified": allow_unverified,
        });
        match scope {
            FlashScope::Keys(keys) => params["keys"] = json!(keys),
            FlashScope::All => params["all"] = json!(true),
        }
        let data = self.call("flash", params)?;
        data["job"].as_u64().context("sidecar 没有返回 job id")
    }

    /// 本地整包镜像：从地址 0 写入，按绑定的设备走同一套作业通道。
    pub fn start_flash_file(
        &mut self,
        binding: &str,
        path: &str,
        client_key: Option<&str>,
    ) -> Result<u64> {
        let data = self.call(
            "flash_file",
            json!({"binding": binding, "path": path, "client_key": client_key}),
        )?;
        data["job"].as_u64().context("sidecar 没有返回 job id")
    }

    pub(crate) fn submit_flash_file(
        &mut self,
        binding: &str,
        expected_device: &DeviceRef,
        path: &str,
        client_key: &str,
    ) -> Result<u64> {
        let data = self.call("flash_file", json!({
            "binding": binding, "expected_device": expected_device, "path": path, "client_key": client_key,
        }))?;
        data["job"].as_u64().context("sidecar 没有返回 job id")
    }

    pub fn job_status(&mut self, job: u64) -> Result<JobStatus> {
        Ok(serde_json::from_value(
            self.call("job_status", json!({"job": job}))?,
        )?)
    }

    pub fn job_events(&mut self, job: u64, from: u64) -> Result<JobEvents> {
        Ok(serde_json::from_value(
            self.call("job_events", json!({"job": job, "from": from}))?,
        )?)
    }

    pub fn list_jobs(&mut self) -> Result<JobList> {
        Ok(serde_json::from_value(self.call("list_jobs", json!({}))?)?)
    }

    /// 阻塞式便利封装：轮询到作业结束，日志逐行回调。
    pub fn flash(
        &mut self,
        binding: &str,
        scope: &FlashScope,
        catalog: &str,
        client_key: Option<&str>,
        allow_unverified: bool,
        mut log: impl FnMut(&str),
    ) -> Result<JobStatus> {
        let key = client_key.map(str::to_string).unwrap_or_else(|| {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{}-{nanos}", std::process::id())
        });
        let job = match self.start_flash(binding, scope, catalog, Some(&key), allow_unverified) {
            Ok(job) => job,
            Err(err) => {
                // 回包丢失时作业可能已经启动：按请求键找回，别让调用方重复提交。
                match self.list_jobs() {
                    Ok(list) => match list.jobs.into_iter().find(|job| job.client_key == key) {
                        Some(found) => {
                            log(&format!("提交回包丢失，已按请求键找回作业 {}", found.id));
                            found.id
                        }
                        None => return Err(err),
                    },
                    Err(_) => return Err(err),
                }
            }
        };
        let mut from = 0;
        loop {
            let events = self.job_events(job, from)?;
            if from < events.base {
                log(&format!(
                    "（日志缺失 {} 条：sidecar 只保留最近部分）",
                    events.base - from
                ));
            }
            for line in &events.lines {
                log(line);
            }
            from = events.next;
            let status = self.job_status(job)?;
            match status.state.as_str() {
                "done" => return Ok(status),
                "failed" | "stopped" | "unknown" => bail!(
                    "{}",
                    status
                        .error
                        .clone()
                        .unwrap_or_else(|| match status.state.as_str() {
                            "unknown" => "烧录结果未知，不要自动重放".into(),
                            "stopped" => "烧录已停止".into(),
                            _ => "烧录未完成".into(),
                        })
                ),
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}
