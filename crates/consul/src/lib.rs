use std::collections::HashMap;
use std::time::{Duration, Instant};

use tracing::{trace, warn, error};
use serde::{Deserialize, Serialize};

use consulrs::service;
use consulrs::client::{ConsulClient, ConsulClientSettingsBuilder};
use consulrs::api::service::requests::RegisterServiceRequestBuilder;

/// 服务查询结果缓存时长。
///
/// `entry_hub_service` 以前**每次**都要走一次 Consul HTTP（跨进程传送、迁移、
/// 建连前都会调），一次查询就是一次网络往返 + JSON 解析，而且是在 Python 持 GIL 的
/// 同步调用里做的。服务列表几秒内不会变，缓存 3 秒足够，失败/过期再查。
const SERVICES_CACHE_TTL: Duration = Duration::from_secs(3);
/// 缓存 key 来自 gate `RequestHubService` 的输入（客户端动态服务名是需求），
/// 不能让它无限增长：超过上限时淘汰最旧条目（P2-5）。
const SERVICES_CACHE_MAX_ENTRIES: usize = 256;

pub struct ConsulImpl {
    client: ConsulClient,
    /// 健康查询直连 `v1/health/service/:name?passing=true`（consulrs 0.1 没暴露该接口）。
    base_url: String,
    token: Option<String>,
    http: reqwest::Client,
    services_cache: HashMap<String, (Vec<ServiceInfo>, Instant)>,
}

#[derive(Clone, Deserialize, Serialize, Debug)]
pub struct ServiceInfo {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub port: u16
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
struct HealthServiceEntry {
    service: HealthService,
    #[serde(default)]
    checks: Vec<HealthCheckStatus>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
struct HealthService {
    #[serde(rename = "ID")]
    id: Option<String>,
    #[serde(rename = "Service")]
    service: Option<String>,
    address: Option<String>,
    port: Option<u64>,
    meta: Option<HashMap<String, String>>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
struct HealthCheckStatus {
    status: Option<String>,
}

impl ConsulImpl  {
    pub fn new(consul_url: String) -> Result<ConsulImpl, Box<dyn std::error::Error>> {
        let setting = ConsulClientSettingsBuilder::default()
            .address(consul_url)
            .build()?;
        let base_url = setting.address.trim_end_matches('/').to_string();
        let token = setting.token.clone();
        let verify = setting.verify;
        let http = reqwest::ClientBuilder::new()
            .danger_accept_invalid_certs(!verify)
            .build()?;
        let _client = ConsulClient::new(setting)?;
        Ok(ConsulImpl {
            client: _client,
            base_url,
            token,
            http,
            services_cache: HashMap::new(),
        })
    }

    pub async fn register(&mut self, name: String, opts: Option<&mut RegisterServiceRequestBuilder>) {
        match service::register(&self.client, &name, opts).await {
            Err(e) => {
                error!("consul register err:{}!", e);
            },
            // 成功不打日志：注册是启动必经步骤，成功是常态。
            // 以前的 `info!("consul register success!")` + consulrs 的 INFO 一起把启动日志刷成噪音。
            Ok(_) => {}
        }
    }

    pub async fn deregister(&mut self, id: String) {
        match service::deregister(&self.client, id.as_str(), None).await {
            Err(e) => {
                error!("consul deregister err:{}!", e);
            },
            // 同 register：成功是常态，不打日志。
            Ok(_) => {}
        }
    }

    pub async fn services(&mut self, name: String) -> Option<Vec<ServiceInfo>> {
        // 命中缓存直接返回（`entry_hub_service` 是热路径：传送/迁移/首次建连都会调）
        if let Some((infos, at)) = self.services_cache.get(&name) {
            if at.elapsed() < SERVICES_CACHE_TTL {
                return Some(infos.clone());
            }
        }

        let url = match reqwest::Url::parse(&format!("{}/v1/health/service", self.base_url)) {
            Ok(mut u) => {
                let _ = u.path_segments_mut().map(|mut p| {
                    p.push(name.as_str());
                });
                u
            }
            Err(e) => {
                error!("consul url parse err:{}!", e);
                self.services_cache.remove(&name);
                return None;
            }
        };
        let mut req = self.http.get(url).query(&[("passing", "true")]);
        if let Some(token) = self.token.as_ref() {
            req = req.header("X-Consul-Token", token);
        }
        let rsp = match req.send().await {
            Err(e) => {
                error!("consul services err:{}!", e);
                // 查询失败就丢掉缓存，下一次调用重新查（不返回可能已经失效的旧实例）
                self.services_cache.remove(&name);
                return None;
            }
            Ok(rsp) => rsp,
        };
        if !rsp.status().is_success() {
            error!("consul services http status:{}!", rsp.status());
            self.services_cache.remove(&name);
            return None;
        }
        let entries: Vec<HealthServiceEntry> = match rsp.json().await {
            Err(e) => {
                error!("consul services decode err:{}!", e);
                self.services_cache.remove(&name);
                return None;
            }
            Ok(v) => v,
        };

        trace!("consul services success!");
        let mut infos: Vec<ServiceInfo> = Vec::new();
        for entry in entries.iter() {
            // `passing=true` 已由服务端过滤，这里再做一次本地校验，避免代理/旧版本忽略参数。
            if entry.checks.iter().any(|c| c.status.as_deref() != Some("passing")) {
                continue;
            }
            let _service = &entry.service;
            let service_id = match _service.id.clone() {
                Some(id) => id,
                None => {
                    warn!("Consul service entry missing service_id, skipping");
                    continue;
                }
            };
            let service_name = match _service.service.clone() {
                Some(name) => name,
                None => {
                    warn!("Consul service entry missing service_name, skipping");
                    continue;
                }
            };
            let address = match _service.address.clone() {
                Some(addr) if !addr.is_empty() => addr,
                _ => {
                    warn!("Consul service entry missing address, skipping");
                    continue;
                }
            };
            let service_port = match _service.port {
                Some(port) => port as u16,
                None => {
                    warn!("Consul service entry missing service_port, skipping");
                    continue;
                }
            };
            let _service_info = ServiceInfo{
                // 优先用注册时写进 meta 的 hub 名：
                // 一个 hub 进程可能注册多个 service（ID 带 service 后缀），
                // 但 hub 之间通信/本地自调用判断用的都是进程级 hub 名。
                id: _service.meta.as_ref()
                    .and_then(|m| m.get("hub_name").cloned())
                    .unwrap_or(service_id),
                name: service_name,
                addr: address,
                port: service_port,
            };
            infos.push(_service_info);
        }
        if !self.services_cache.contains_key(&name) && self.services_cache.len() >= SERVICES_CACHE_MAX_ENTRIES {
            // 缓存已达上限：淘汰最旧的一条（线性扫描 256 条足够便宜）。
            if let Some(_oldest) = self.services_cache.iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
            {
                self.services_cache.remove(&_oldest);
            }
        }
        self.services_cache.insert(name, (infos.clone(), Instant::now()));
        Some(infos)
    }
}