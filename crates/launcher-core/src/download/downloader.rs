//! 并发下载器：SHA1 校验、失败重试与下载源切换，规则与 PCL 社区版的下载引擎一致。
//!
//! 所有连接（小文件与大文件的各个分段）共用一个连接池，总数不超过设置的并发数（默认 64）。
//! 4MB 以上的文件切成约 8MB 的分段，每个文件最多 8 个连接；分段停滞或明显慢于其他分段时重连并拆分。
//! 每个文件依次尝试各个下载源，共 4 轮。

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::Serialize;
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::http::HttpClient;
use crate::error::{CoreError, IoContext, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadTask {
    pub url: String,
    pub path: PathBuf,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    split_allowed: bool,
    fallback_urls: Vec<String>,
}

impl DownloadTask {
    pub fn new(url: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        DownloadTask {
            url: url.into(),
            path: path.into(),
            sha1: None,
            size: None,
            split_allowed: true,
            fallback_urls: Vec::new(),
        }
    }

    pub(crate) fn with_fallbacks(mut self, urls: &[String]) -> Self {
        self.fallback_urls = urls.to_vec();
        self
    }

    fn candidates(&self, http: &HttpClient) -> Vec<String> {
        let mut urls = http.file_candidates(&self.url, self.sha1.as_deref());
        if self.fallback_urls.is_empty() {
            return urls;
        }
        for alternate in &self.fallback_urls {
            for url in http.file_candidates(alternate, self.sha1.as_deref()) {
                if !urls.contains(&url) {
                    urls.push(url);
                }
            }
        }
        // 多个 CDN 可能共用同一镜像。保留清单内的先后顺序，再按用户的源偏好分组。
        let mirrors_first = match http.source() {
            super::source::DownloadSource::Auto => !http.checks_slowness(),
            super::source::DownloadSource::Bmclapi => true,
            super::source::DownloadSource::Official => false,
        };
        urls.sort_by_key(|url| {
            let declared = url == &self.url || self.fallback_urls.contains(url);
            declared == mirrors_first
        });
        urls
    }

    pub fn sha1(mut self, sha1: Option<impl Into<String>>) -> Self {
        self.sha1 = sha1.map(Into::into).filter(|s: &String| !s.is_empty());
        self
    }

    pub fn size(mut self, size: Option<u64>) -> Self {
        self.size = size.filter(|s| *s > 0);
        self
    }

    /// 索引会阻塞后续的全部资源任务。整文件下载能在同一次请求中测速、换源和校验。
    pub(crate) fn without_splitting(mut self) -> Self {
        self.split_allowed = false;
        self
    }
}

/// 取消标记，可在多个任务间共享。
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(CoreError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub total_files: usize,
    pub done_files: usize,
    pub failed_files: usize,
    pub total_bytes: u64,
    pub done_bytes: u64,
    /// 字节/秒
    pub speed: u64,
}

#[derive(Default)]
struct Counters {
    total_files: AtomicUsize,
    done_files: AtomicUsize,
    failed_files: AtomicUsize,
    total_bytes: AtomicU64,
    done_bytes: AtomicU64,
    /// 实际从网络读取的字节数，用于计算速度
    net_bytes: AtomicU64,
}

impl Counters {
    /// 还没完成（含正在下载）的文件数
    fn remaining_files(&self) -> usize {
        let finished = self.done_files.load(Ordering::Relaxed) + self.failed_files.load(Ordering::Relaxed);
        self.total_files.load(Ordering::Relaxed).saturating_sub(finished)
    }

    fn snapshot(&self, total_files: usize, speed: u64) -> Progress {
        Progress {
            total_files,
            done_files: self.done_files.load(Ordering::Relaxed),
            failed_files: self.failed_files.load(Ordering::Relaxed),
            total_bytes: self.total_bytes.load(Ordering::Relaxed),
            done_bytes: self.done_bytes.load(Ordering::Relaxed),
            speed,
        }
    }
}

pub type ProgressFn = Arc<dyn Fn(Progress) + Send + Sync>;

/// 已校验文件的记录：路径 → (大小, 修改时间, SHA1)。
///
/// 启动前补全文件时，大小与修改时间都没变的文件直接视为校验通过，不再重新计算哈希
/// （依赖库常有几百 MB，每次都计算会明显拖慢启动，Windows 上读取时还会被杀毒软件扫描）。
/// 文件被替换或修改后修改时间会变，仍会重新校验。
#[derive(Default)]
pub struct VerifyCache {
    file: PathBuf,
    map: std::sync::Mutex<HashMap<PathBuf, (u64, u128, String)>>,
    dirty: AtomicBool,
}

impl VerifyCache {
    /// 同时进行的任务（例如安装的同时启动游戏）共用同一份记录，不会互相覆盖对方新增的记录。
    /// 没有任务在使用时记录从内存中释放（几千个文件的记录约 1～2MB），下次使用时重新读取文件。
    pub fn shared(file: PathBuf) -> Arc<Self> {
        static CACHES: std::sync::OnceLock<std::sync::Mutex<HashMap<PathBuf, std::sync::Weak<VerifyCache>>>> = std::sync::OnceLock::new();
        let mut caches = CACHES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cache) = caches.get(&file).and_then(std::sync::Weak::upgrade) {
            return cache;
        }
        let cache = Arc::new(Self::load(file.clone()));
        caches.insert(file, Arc::downgrade(&cache));
        cache
    }

    /// 读取记录文件；不存在或损坏时从空记录开始。
    pub fn load(file: PathBuf) -> Self {
        let mut map = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&file) {
            for line in text.lines() {
                let mut it = line.splitn(4, '\t');
                if let (Some(sha1), Some(size), Some(mtime), Some(path)) = (it.next(), it.next(), it.next(), it.next()) {
                    if let (Ok(size), Ok(mtime)) = (size.parse(), mtime.parse()) {
                        map.insert(PathBuf::from(path), (size, mtime, sha1.to_string()));
                    }
                }
            }
        }
        VerifyCache { file, map: std::sync::Mutex::new(map), dirty: AtomicBool::new(false) }
    }

    fn stamp(meta: &std::fs::Metadata) -> u128 {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }

    fn known(&self, path: &Path, meta: &std::fs::Metadata, sha1: &str) -> bool {
        let stamp = Self::stamp(meta);
        self.map
            .lock()
            .is_ok_and(|m| m.get(path).is_some_and(|(size, mtime, h)| *size == meta.len() && *mtime == stamp && stamp != 0 && h.eq_ignore_ascii_case(sha1)))
    }

    fn record(&self, path: &Path, sha1: &str) {
        let Ok(meta) = std::fs::metadata(path) else { return };
        if let Ok(mut m) = self.map.lock() {
            m.insert(path.to_path_buf(), (meta.len(), Self::stamp(&meta), sha1.to_ascii_lowercase()));
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// 有变化时写回记录文件（先写临时文件再替换）。
    pub fn save(&self) {
        if !self.dirty.swap(false, Ordering::Relaxed) {
            return;
        }
        let Ok(m) = self.map.lock() else { return };
        let mut text = String::with_capacity(m.len() * 120);
        for (path, (size, mtime, sha1)) in m.iter() {
            if path.exists() {
                text.push_str(&format!("{sha1}\t{size}\t{mtime}\t{}\n", path.display()));
            }
        }
        drop(m);
        let tmp = self.file.with_extension("tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &self.file);
        }
    }
}

#[derive(Clone)]
pub struct Downloader {
    http: HttpClient,
    concurrency: usize,
    retries: u32,
    /// 连接池：所有正在进行的请求共用，总数不超过并发数
    connections: Arc<Semaphore>,
    /// 已校验文件的记录（可选）
    verified: Option<Arc<VerifyCache>>,
}

impl Downloader {
    pub fn new(http: HttpClient, concurrency: usize) -> Self {
        Downloader {
            http,
            concurrency: concurrency.clamp(1, 256),
            // 与 PCL 相同：每个文件把所有下载源轮流试 4 轮
            retries: 4,
            connections: Arc::new(Semaphore::new(concurrency.clamp(1, 256))),
            verified: None,
        }
    }

    /// 使用已校验文件的记录，跳过没有变化的文件的哈希计算。
    pub fn with_verify_cache(mut self, cache: Arc<VerifyCache>) -> Self {
        self.verified = Some(cache);
        self
    }

    /// 文件是否存在且（如提供）大小与 SHA1 都匹配；有记录且没有变化时不重新计算哈希。
    async fn is_valid_cached(&self, task: &DownloadTask) -> Result<bool> {
        if let (Some(cache), Some(sha1)) = (&self.verified, task.sha1.as_deref()) {
            if let Ok(meta) = tokio::fs::metadata(&task.path).await {
                if meta.is_file() && task.size.is_none_or(|s| s == meta.len()) && cache.known(&task.path, &meta, sha1) {
                    return Ok(true);
                }
            }
            let ok = is_valid(&task.path, Some(sha1), task.size).await?;
            if ok {
                cache.record(&task.path, sha1);
            }
            return Ok(ok);
        }
        is_valid(&task.path, task.sha1.as_deref(), task.size).await
    }

    /// 与其他下载器共用同一个连接池（与 PCL 相同：同时进行的所有下载任务合计不超过并发数）。
    pub fn with_connections(mut self, pool: Arc<Semaphore>) -> Self {
        self.connections = pool;
        self
    }

    /// 占用连接池中的一个连接，返回的许可释放时归还。
    async fn connection(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.connections.clone().acquire_owned().await.expect("connection pool closed")
    }

    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    /// 下载全部任务。已存在且校验通过的文件会被跳过。
    pub async fn download_all(
        &self,
        tasks: Vec<DownloadTask>,
        on_progress: ProgressFn,
        cancel: &CancelToken,
    ) -> Result<()> {
        // 同一路径只下载一次
        let mut seen = HashSet::new();
        let tasks: Vec<_> = tasks
            .into_iter()
            .filter(|t| seen.insert(t.path.clone()))
            .collect();
        let total_files = tasks.len();
        let counters = Arc::new(Counters::default());
        counters.total_files.store(total_files, Ordering::Relaxed);
        counters.total_bytes.store(
            tasks.iter().filter_map(|t| t.size).sum(),
            Ordering::Relaxed,
        );

        // 进度上报：每 200ms 一次，速度做指数平滑
        let reporter = {
            let counters = counters.clone();
            let on_progress = on_progress.clone();
            tokio::spawn(async move {
                let mut last_bytes = 0u64;
                let mut last_at = Instant::now();
                let mut speed = 0f64;
                let mut ticker = tokio::time::interval(Duration::from_millis(200));
                loop {
                    ticker.tick().await;
                    let now = Instant::now();
                    let bytes = counters.net_bytes.load(Ordering::Relaxed);
                    let dt = now.duration_since(last_at).as_secs_f64().max(0.001);
                    let inst = bytes.saturating_sub(last_bytes) as f64 / dt;
                    speed = if speed == 0.0 { inst } else { speed * 0.7 + inst * 0.3 };
                    last_bytes = bytes;
                    last_at = now;
                    on_progress(counters.snapshot(total_files, speed as u64));
                }
            })
        };

        // 已经存在的文件先在一个后台线程里集中检查（大小，以及校验记录）：
        // 启动前补全文件时几千个文件绝大多数都在，逐个创建异步任务再切换到阻塞线程池读取文件信息要慢得多
        let mut tasks = self.skip_present(tasks, &counters, cancel).await?;
        // 大文件先开始（来自 v1.1.22）：避免清单尾部的大文件到最后才下载，拖慢收尾
        tasks.sort_by_key(|t| std::cmp::Reverse(t.size.unwrap_or(0)));

        let semaphore = Arc::new(Semaphore::new(self.concurrency));
        let mut set = JoinSet::new();
        for task in tasks {
            let sem = semaphore.clone();
            let this = self.clone();
            let counters = counters.clone();
            let cancel = cancel.clone();
            set.spawn(async move {
                let _permit = sem.acquire_owned().await.expect("semaphore closed");
                cancel.check()?;
                let single = total_files == 1;
                let r = this.download_one(&task, &counters, &cancel, single).await;
                if r.is_ok() {
                    if let (Some(cache), Some(sha1)) = (&this.verified, task.sha1.as_deref()) {
                        cache.record(&task.path, sha1);
                    }
                }
                match &r {
                    Ok(()) => counters.done_files.fetch_add(1, Ordering::Relaxed),
                    Err(_) => counters.failed_files.fetch_add(1, Ordering::Relaxed),
                };
                r
            });
        }

        let mut first_err: Option<CoreError> = None;
        let mut failed = 0;
        while let Some(joined) = set.join_next().await {
            let r = joined.unwrap_or_else(|e| Err(CoreError::InvalidData(format!("下载任务异常退出：{e}"))));
            if let Err(e) = r {
                if matches!(e, CoreError::Cancelled) {
                    set.abort_all();
                    reporter.abort();
                    return Err(CoreError::Cancelled);
                }
                log::warn!("下载失败: {e}");
                failed += 1;
                first_err.get_or_insert(e);
            }
        }
        reporter.abort();
        on_progress(counters.snapshot(total_files, 0));
        if let Some(cache) = &self.verified {
            let cache = cache.clone();
            let _ = tokio::task::spawn_blocking(move || cache.save()).await;
        }

        match first_err {
            None => Ok(()),
            Some(e) if total_files == 1 => Err(e),
            Some(e) => Err(CoreError::DownloadFailed {
                failed,
                total: total_files,
                first: Box::new(e),
            }),
        }
    }

    /// 去掉不需要下载的任务：文件已存在、大小一致，并且不需要校验哈希或校验记录表明它没有变化。
    /// 需要重新计算哈希或下载的任务原样返回。
    async fn skip_present(&self, tasks: Vec<DownloadTask>, counters: &Arc<Counters>, cancel: &CancelToken) -> Result<Vec<DownloadTask>> {
        if tasks.len() < 2 {
            return Ok(tasks);
        }
        let cache = self.verified.clone();
        let counters = counters.clone();
        let stop = cancel.clone();
        let rest = tokio::task::spawn_blocking(move || {
            let mut rest = Vec::new();
            let mut stopped = false;
            for (i, task) in tasks.into_iter().enumerate() {
                // 被取消时不再检查
                stopped = stopped || (i % 256 == 0 && stop.is_cancelled());
                if stopped {
                    rest.push(task);
                    continue;
                }
                let present = std::fs::metadata(&task.path).is_ok_and(|meta| {
                    meta.is_file()
                        && task.size.is_none_or(|s| s == meta.len())
                        && match (&task.sha1, &cache) {
                            (None, _) => true,
                            (Some(sha1), Some(cache)) => cache.known(&task.path, &meta, sha1),
                            (Some(_), None) => false,
                        }
                });
                if present {
                    if let Some(size) = task.size {
                        counters.done_bytes.fetch_add(size, Ordering::Relaxed);
                    }
                    counters.done_files.fetch_add(1, Ordering::Relaxed);
                } else {
                    rest.push(task);
                }
            }
            rest
        })
        .await
        .map_err(|e| CoreError::InvalidData(format!("检查文件时出错：{e}")))?;
        cancel.check()?;
        Ok(rest)
    }

    async fn download_one(
        &self,
        task: &DownloadTask,
        counters: &Arc<Counters>,
        cancel: &CancelToken,
        single: bool,
    ) -> Result<()> {
        if self.is_valid_cached(task).await? {
            if let Some(size) = task.size {
                counters.done_bytes.fetch_add(size, Ordering::Relaxed);
            }
            return Ok(());
        }
        if let Some(parent) = task.path.parent() {
            tokio::fs::create_dir_all(parent).await.at(parent)?;
        }
        let candidates = task.candidates(&self.http);
        self.download_from_sources(task, &candidates, counters, cancel, single).await
    }

    /// 依次尝试各个下载源，共 `retries` 轮，轮与轮之间随机等待一小段时间。
    async fn download_from_sources(
        &self,
        task: &DownloadTask,
        candidates: &[String],
        counters: &Arc<Counters>,
        cancel: &CancelToken,
        single: bool,
    ) -> Result<()> {
        let mut last_err = None;
        'attempts: for attempt in 0..self.retries {
            for (i, url) in candidates.iter().enumerate() {
                cancel.check()?;
                let written = Arc::new(AtomicU64::new(0));
                let mut counted_total = 0u64;
                // 官方优先模式下，第一个（官方）地址缓慢时可以换用后面的镜像
                let can_switch = i == 0 && candidates.len() > 1 && self.http.checks_slowness();
                // 最后一次尝试不再因为缓慢而中断，网络本身很慢时至少能下完
                let last_try = attempt + 1 == self.retries && i + 1 == candidates.len();
                let result = self
                    .download_single(url, &candidates[i + 1..], task, counters, cancel, &written, &mut counted_total, can_switch, !last_try, single)
                    .await;
                match result {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        // 没下完的临时文件不留在磁盘上
                        let _ = tokio::fs::remove_file(part_path(&task.path)).await;
                        if matches!(e, CoreError::Cancelled) {
                            return Err(e);
                        }
                        // 回滚本次尝试计入的进度（大小未知的文件，总大小是从响应里临时加上的，也要回滚，否则重试时会重复累加）
                        counters.done_bytes.fetch_sub(written.load(Ordering::Relaxed), Ordering::Relaxed);
                        counters.total_bytes.fetch_sub(counted_total, Ordering::Relaxed);
                        log::debug!("下载 {url} 第 {} 次失败: {e}", attempt + 1);
                        // 404 在其它镜像上可能存在，但重试同一地址没有意义
                        let fatal = matches!(e, CoreError::HttpStatus { status: 404, .. });
                        last_err = Some(e);
                        if fatal && candidates.len() == 1 {
                            break 'attempts;
                        }
                    }
                }
            }
            if attempt + 1 < self.retries {
                tokio::time::sleep(jitter(300, 500 + 300 * u64::from(attempt))).await;
            }
        }
        Err(last_err.unwrap_or(CoreError::Cancelled))
    }

    /// 从一个下载源下载：大文件分段下载，服务器不支持分段或文件较小时顺序下载。
    #[allow(clippy::too_many_arguments)]
    async fn download_single(
        &self,
        url: &str,
        alternates: &[String],
        task: &DownloadTask,
        counters: &Arc<Counters>,
        cancel: &CancelToken,
        written: &Arc<AtomicU64>,
        counted_total: &mut u64,
        can_switch: bool,
        can_restart: bool,
        single: bool,
    ) -> Result<()> {
        // 大小已知时按大小决定；单独下载一个大小未知的文件时先探测（批量任务里的小文件不逐个探测）
        let size = match task.size {
            Some(size) => Some(size),
            None if single && task.split_allowed => self.probe_size(url).await,
            None => None,
        };
        if let Some(size) = size.filter(|s| task.split_allowed && *s >= SEGMENT_FILE_MIN) {
            if task.size.is_none() {
                counters.total_bytes.fetch_add(size, Ordering::Relaxed);
                *counted_total = size;
            }
            if self.download_segmented(url, alternates, can_switch, task, size, counters, cancel, written).await? {
                return Ok(());
            }
            log::info!("{url} 不支持可靠的分段下载，改用顺序下载");
            counters.done_bytes.fetch_sub(written.swap(0, Ordering::Relaxed), Ordering::Relaxed);
            counters.total_bytes.fetch_sub(std::mem::take(counted_total), Ordering::Relaxed);
        }
        let mut done = 0u64;
        let r = self.fetch_to(url, task, counters, cancel, &mut done, counted_total, can_switch, can_restart).await;
        written.fetch_add(done, Ordering::Relaxed);
        r
    }

    /// 用 `Range: bytes=0-0` 探测文件大小；服务器不支持分段时返回 `None`。
    async fn probe_size(&self, url: &str) -> Option<u64> {
        let _conn = self.connection().await;
        let req = self.http.raw().get(url).header("Range", "bytes=0-0").header("Accept-Encoding", "identity");
        let resp = tokio::time::timeout(REQUEST_TIMEOUT, req.send()).await.ok()?.ok()?;
        if resp.status().as_u16() != 206 {
            return None;
        }
        let range = resp.headers().get("content-range")?.to_str().ok()?.strip_prefix("bytes ")?.to_string();
        let (span, total) = range.split_once('/')?;
        (span.trim() == "0-0").then_some(())?;
        total.trim().parse().ok().filter(|n| *n > 0)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_to(
        &self,
        url: &str,
        task: &DownloadTask,
        counters: &Counters,
        cancel: &CancelToken,
        written: &mut u64,
        counted_total: &mut u64,
        can_switch: bool,
        can_restart: bool,
    ) -> Result<()> {
        let slow = || {
            self.http.mark_official_slow();
            CoreError::InvalidData(format!("{url} 下载缓慢，换用镜像源"))
        };
        let stalled = || CoreError::InvalidData(format!("{url} 下载停滞，重新连接"));
        let _conn = self.connection().await;
        let send = self.http.raw().get(url).send();
        let resp = if can_switch {
            match tokio::time::timeout(SLOW_RESPONSE, send).await {
                Ok(r) => r,
                Err(_) => return Err(slow()),
            }
        } else {
            match tokio::time::timeout(STALL, send).await {
                Ok(r) => r,
                Err(_) => return Err(stalled()),
            }
        }
        .map_err(|e| CoreError::network(url, e))?;
        if !resp.status().is_success() {
            return Err(CoreError::HttpStatus {
                url: url.to_string(),
                status: resp.status().as_u16(),
            });
        }
        if task.size.is_none() {
            if let Some(len) = resp.content_length() {
                counters.total_bytes.fetch_add(len, Ordering::Relaxed);
                *counted_total = len;
            }
        }

        let expected_len = task.size.or(resp.content_length()).unwrap_or(0);
        let started = Instant::now();
        let part = part_path(&task.path);
        // 写入缓冲：tokio 的每次文件写入都要切换到阻塞线程池，攒到 256KB 再写可以大幅减少切换
        // 缓冲不超过文件本身的大小：资源文件大多只有几 KB 到几十 KB，同时下载几十个时不必各占 256KB
        let buffer = if expected_len > 0 { (expected_len.min(256 * 1024) as usize).max(8 * 1024) } else { 256 * 1024 };
        let mut file = tokio::io::BufWriter::with_capacity(buffer, tokio::fs::File::create(&part).await.at(&part)?);
        let mut hasher = Sha1::new();
        let mut stream = resp.bytes_stream();
        loop {
            // 连接停滞（服务器不再发送数据）时断开重试，不等网络层 30 秒的超时
            let next = match tokio::time::timeout(STALL, stream.next()).await {
                Ok(next) => next,
                Err(_) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(stalled());
                }
            };
            let Some(chunk) = next else { break };
            if cancel.is_cancelled() {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(CoreError::Cancelled);
            }
            let chunk = chunk.map_err(|e| CoreError::network(url, e))?;
            self.http.limiter().take(chunk.len() as u64).await;
            hasher.update(&chunk);
            file.write_all(&chunk).await.at(&part)?;
            let n = chunk.len() as u64;
            *written += n;
            counters.done_bytes.fetch_add(n, Ordering::Relaxed);
            counters.net_bytes.fetch_add(n, Ordering::Relaxed);
            // 大文件持续低速：放弃官方源，换用镜像（限速时不判断）
            if can_switch && self.http.limiter().rate() == 0 {
                let secs = started.elapsed().as_secs_f64();
                let remaining = expected_len.saturating_sub(*written);
                if secs > SLOW_CHECK_AFTER
                    && remaining > SLOW_MIN_REMAINING
                    && (*written as f64 / secs) < SLOW_SPEED
                {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(slow());
                }
            }
            // 批量下载的最后几个文件：带宽都留给它们了，仍然很慢说明这个连接有问题，断开重连或换源
            if can_restart
                && self.http.limiter().rate() == 0
                && counters.total_files.load(Ordering::Relaxed) > TAIL_FILES
                && tail_too_slow(counters.remaining_files(), started.elapsed(), *written, expected_len)
            {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(CoreError::InvalidData(format!("{url} 下载缓慢，重新连接")));
            }
        }
        file.flush().await.at(&part)?;
        drop(file);

        let actual = hex::encode(hasher.finalize());
        if let Some(expected) = &task.sha1 {
            if !expected.eq_ignore_ascii_case(&actual) {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(CoreError::Checksum {
                    path: task.path.clone(),
                    expected: expected.clone(),
                    actual,
                });
            }
        }
        tokio::fs::rename(&part, &task.path).await.at(&task.path)?;
        Ok(())
    }
}

/// 连接多久没有收到数据视为停滞，断开重试。
const STALL: Duration = Duration::from_secs(10);
/// 剩余文件不多于这个数时进入收尾阶段。
const TAIL_FILES: usize = 8;
/// 收尾阶段：下载超过这个时间仍低于 TAIL_SPEED 的文件断开重连。
const TAIL_CHECK_AFTER: Duration = Duration::from_secs(6);
const TAIL_SPEED: f64 = 32.0 * 1024.0;

/// 收尾阶段的文件是否慢得应该重新连接。
fn tail_too_slow(remaining_files: usize, elapsed: Duration, written: u64, expected: u64) -> bool {
    if remaining_files > TAIL_FILES || elapsed < TAIL_CHECK_AFTER {
        return false;
    }
    if expected > 0 && written >= expected {
        return false;
    }
    (written as f64 / elapsed.as_secs_f64()) < TAIL_SPEED
}

/// 官方源响应超过这个时间视为缓慢（与 PCL 相同为 4 秒）。
const SLOW_RESPONSE: Duration = Duration::from_secs(4);
/// 开始下载多久后检查速度（秒）。
const SLOW_CHECK_AFTER: f64 = 4.0;
/// 低于这个速度（字节/秒）视为缓慢。
const SLOW_SPEED: f64 = 64.0 * 1024.0;
/// 剩余不足这个大小时不再切换，直接下完。
const SLOW_MIN_REMAINING: u64 = 512 * 1024;

// ─── 分段下载（规则与 PCL 社区版的下载引擎一致） ───
//
// 4MB 以上的文件预先切成约 8MB 的分段，最多 8 个连接同时下载；所有连接（含小文件）共用同一个连接池。
// 分段 15 秒收不到数据、或下载 8 秒后速度明显低于其他分段时断开重连，剩余部分足够大时再对半拆开。

/// 不小于这个大小的文件才分段下载（小于 8MB 的文件先用一个连接，慢时再由空闲连接分担）。
const SEGMENT_FILE_MIN: u64 = 1024 * 1024;
/// 空闲连接分担其他分段：平均每个连接低于这个速度（字节/秒）才分担，网络很快时一个连接就能跑满带宽。
const STEAL_BELOW_PER_CONN: f64 = 1.5 * 1024.0 * 1024.0;
/// 剩余不少于这个大小的分段才分出一半。
const STEAL_MIN_REMAINING: u64 = 512 * 1024;
/// 两次分担之间至少间隔这么久，让新连接先测出速度。
const STEAL_INTERVAL: Duration = Duration::from_millis(300);
/// 预先切分的目标分段大小。
const SEGMENT_TARGET: u64 = 8 * 1024 * 1024;
/// 预先切分的最多分段数，重连拆分后最多到它的两倍。
const SEGMENT_MAX: usize = 1024;
/// 每个文件最多同时使用的连接数。
const SEGMENT_CONNECTIONS: usize = 8;
/// 分段多久收不到数据视为停滞。
const SEGMENT_READ_TIMEOUT: Duration = Duration::from_secs(15);
/// 等待服务器响应的时间。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 分段下载多久后开始比较速度。
const SEGMENT_SLOW_AFTER: Duration = Duration::from_secs(8);
/// 绝对低速：低于它、并且有其他分段明显更快时重连。
const SEGMENT_SLOW_SPEED: f64 = 50.0 * 1024.0;
/// 被比较的分段至少要有这个速度，才说明「别的连接确实更快」。
const SEGMENT_FAST_SPEED: f64 = 128.0 * 1024.0;
/// 剩余不少于这个大小的分段重连时对半拆开。
const SEGMENT_SPLIT_REMAINING: u64 = 2 * 1024 * 1024;
/// 剩余不足这个大小的分段不再因为慢而重连。
const SEGMENT_RESTART_REMAINING: u64 = 1024 * 1024;
/// 每个分段最多重连的次数，超过后这个下载源判为失败。
const SEGMENT_RETRIES: u32 = 2;
/// 分段写入磁盘的缓冲大小。
const SEGMENT_FLUSH: usize = 256 * 1024;

/// 分段的速度是否明显低于其他分段（`others` 为其他活跃分段或最近完成的分段的速度，字节/秒）。
fn segment_too_slow(own: f64, others: &[f64]) -> bool {
    let mut rates: Vec<f64> = others.iter().copied().filter(|r| *r > 0.0).collect();
    if rates.is_empty() {
        return false;
    }
    rates.sort_by(|a, b| a.total_cmp(b));
    let median = rates[rates.len() / 2];
    let fastest = rates[rates.len() - 1];
    // 至少要有一个分段明显更快：所有连接都被同一个源限速时，不让它们一起反复重连
    let clearly_faster = fastest >= SEGMENT_FAST_SPEED && own * 4.0 < fastest;
    let relatively_slow = median >= SEGMENT_FAST_SPEED && own * 4.0 < median;
    relatively_slow || (own < SEGMENT_SLOW_SPEED && clearly_faster)
}

/// 把文件切成大小相近的分段，返回 (起点, 终点（含）)。
fn initial_segments(size: u64) -> Vec<(u64, u64)> {
    let count = size.div_ceil(SEGMENT_TARGET).clamp(1, SEGMENT_MAX as u64);
    let each = size.div_ceil(count);
    (0..count)
        .map(|i| (i * each, ((i + 1) * each).min(size) - 1))
        .filter(|(a, b)| a <= b)
        .collect()
}

/// 300ms 到 `max` 毫秒之间的随机等待（错开重试，避免同时打到服务器）。
fn jitter(min_ms: u64, max_ms: u64) -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    Duration::from_millis(min_ms + nanos % (max_ms.saturating_sub(min_ms).max(1)))
}

#[derive(Debug, Clone)]
struct Segment {
    id: usize,
    start: u64,
    /// 终点（含）
    end: u64,
    downloaded: u64,
    failures: u32,
}

impl Segment {
    fn offset(&self) -> u64 {
        self.start + self.downloaded
    }
    fn remaining(&self) -> u64 {
        (self.end + 1).saturating_sub(self.offset())
    }
}

#[derive(Default)]
struct Session {
    queue: std::collections::VecDeque<Segment>,
    /// 还没完成的分段数（含正在下载的）
    outstanding: usize,
    next_id: usize,
    /// 活跃分段的速度：分段 → (字节/秒, 更新时间)
    rates: HashMap<usize, (f64, Instant)>,
    /// 最近完成的分段的速度（尾段已没有其他连接时用作比较基准）
    completed: std::collections::VecDeque<f64>,
    failure: Option<CoreError>,
    /// 下载源：当前源与后面可以换用的源
    sources: Vec<String>,
    /// 正在使用的下载源
    current: usize,
    /// 正在下载的分段：分段 → (已收到的位置, 终点（含）)；终点可能被空闲连接分走后半段而提前
    active: HashMap<usize, (u64, u64)>,
    last_steal: Option<Instant>,
}

impl Session {
    /// 队列空了而连接空闲时，把最慢的正在下载的分段剩余部分分出后一半（参照 v1.1.22 的动态拆分）。
    fn steal(&mut self) -> Option<Segment> {
        if self.last_steal.is_some_and(|t| t.elapsed() < STEAL_INTERVAL) {
            return None;
        }
        let fresh: Vec<f64> = self.rates.values().filter(|(_, at)| at.elapsed() <= Duration::from_secs(2)).map(|(r, _)| *r).collect();
        if fresh.is_empty() || fresh.iter().sum::<f64>() / fresh.len() as f64 >= STEAL_BELOW_PER_CONN {
            return None;
        }
        let (&id, &(pos, end)) = self
            .active
            .iter()
            .filter(|(id, (pos, end))| self.rates.contains_key(id) && (end + 1).saturating_sub(*pos) >= STEAL_MIN_REMAINING)
            .max_by_key(|(_, (pos, end))| (end + 1).saturating_sub(*pos))?;
        let mid = pos + (end + 1 - pos) / 2;
        self.active.insert(id, (pos, mid - 1));
        let new = Segment { id: self.next_id, start: mid, end, downloaded: 0, failures: 0 };
        self.next_id += 1;
        self.outstanding += 1;
        self.last_steal = Some(Instant::now());
        Some(new)
    }
}

/// 分段下载中不可恢复、需要整个文件换源或改用顺序下载的情况。
enum SegmentError {
    /// 服务器不支持按范围下载
    NoRanges,
    /// 可以重连的错误（超时、连接断开、速度太慢）
    Retry(CoreError),
    /// 换源也没用或已取消
    Fatal(CoreError),
    /// 整个文件换用了下一个下载源，分段从断点改用新源继续
    Switched,
}

impl Downloader {
    /// 按分段下载 `url`；返回 `Ok(false)` 表示服务器不支持分段，应改用顺序下载。
    #[allow(clippy::too_many_arguments)]
    async fn download_segmented(
        &self,
        url: &str,
        alternates: &[String],
        can_switch: bool,
        task: &DownloadTask,
        size: u64,
        counters: &Arc<Counters>,
        cancel: &CancelToken,
        written: &Arc<AtomicU64>,
    ) -> Result<bool> {
        let part = part_path(&task.path);
        {
            let f = tokio::fs::File::create(&part).await.at(&part)?;
            f.set_len(size).await.at(&part)?;
        }
        let segments = initial_segments(size);
        // 每个文件最多 8 个连接：多出的连接先空闲，有分段变慢时分担它的后半段
        let workers = SEGMENT_CONNECTIONS;
        let session = Arc::new(std::sync::Mutex::new(Session {
            outstanding: segments.len(),
            next_id: segments.len(),
            queue: segments
                .into_iter()
                .enumerate()
                .map(|(id, (start, end))| Segment { id, start, end, downloaded: 0, failures: 0 })
                .collect(),
            sources: std::iter::once(url.to_string()).chain(alternates.iter().cloned()).collect(),
            ..Session::default()
        }));
        let wake = Arc::new(tokio::sync::Notify::new());
        let no_ranges = Arc::new(AtomicBool::new(false));
        let mut set = JoinSet::new();
        for _ in 0..workers {
            let this = self.clone();
            let (session, wake, no_ranges, counters, cancel, written) =
                (session.clone(), wake.clone(), no_ranges.clone(), counters.clone(), cancel.clone(), written.clone());
            let part = part.clone();
            set.spawn(async move {
                this.segment_worker(&part, &session, &wake, &no_ranges, &counters, &cancel, &written).await
            });
        }
        // 自动模式下官方源整体很慢（所有连接都慢，分段之间比不出快慢）时，剩余部分换用镜像继续，
        // 已下载的分段保留；之后的文件也优先使用镜像
        let mut window = (Instant::now(), written.load(Ordering::Relaxed));
        loop {
            tokio::select! {
                joined = set.join_next() => if joined.is_none() { break },
                _ = tokio::time::sleep(Duration::from_millis(500)) => {
                    if !can_switch || self.http.limiter().rate() > 0 || window.0.elapsed().as_secs_f64() < SLOW_CHECK_AFTER {
                        continue;
                    }
                    let now = written.load(Ordering::Relaxed);
                    let speed = now.saturating_sub(window.1) as f64 / window.0.elapsed().as_secs_f64();
                    window = (Instant::now(), now);
                    let switched = {
                        let mut s = session.lock().expect("segment session");
                        let per_conn = speed / s.rates.len().max(1) as f64;
                        if s.current == 0 && s.sources.len() > 1 && size.saturating_sub(now) > SLOW_MIN_REMAINING && per_conn < SLOW_SPEED {
                            s.current = 1;
                            log::info!("{url} 下载缓慢（每个连接约 {:.0} KB/s），剩余部分换用 {}", per_conn / 1024.0, s.sources[1]);
                            true
                        } else {
                            false
                        }
                    };
                    if switched {
                        self.http.mark_official_slow();
                        wake.notify_waiters();
                    }
                }
            }
        }

        let failure = session.lock().expect("segment session").failure.take();
        if no_ranges.load(Ordering::Relaxed) {
            let _ = tokio::fs::remove_file(&part).await;
            return Ok(false);
        }
        if let Some(e) = failure {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }
        if cancel.is_cancelled() {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(CoreError::Cancelled);
        }
        // 分段写入无法边下边算，完成后统一校验
        if let Some(expected) = &task.sha1 {
            let p = part.clone();
            let actual = tokio::task::spawn_blocking(move || sha1_file(&p))
                .await
                .map_err(|e| CoreError::InvalidData(e.to_string()))??;
            if !expected.eq_ignore_ascii_case(&actual) {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(CoreError::Checksum { path: task.path.clone(), expected: expected.clone(), actual });
            }
        }
        tokio::fs::rename(&part, &task.path).await.at(&task.path)?;
        Ok(true)
    }

    /// 一个连接：不断从队列取分段下载，直到全部完成或出错。
    #[allow(clippy::too_many_arguments)]
    async fn segment_worker(
        &self,
        part: &Path,
        session: &std::sync::Mutex<Session>,
        wake: &tokio::sync::Notify,
        no_ranges: &AtomicBool,
        counters: &Counters,
        cancel: &CancelToken,
        written: &AtomicU64,
    ) {
        loop {
            let next = {
                let mut s = session.lock().expect("segment session");
                if s.failure.is_some() || s.outstanding == 0 || no_ranges.load(Ordering::Relaxed) {
                    return;
                }
                let source = s.current;
                let seg = s.queue.pop_front().or_else(|| s.steal());
                seg.map(|seg| (seg, source, s.sources[source].clone()))
            };
            let Some((mut seg, source, url)) = next else {
                // 其他连接还在下载：等它们完成或拆出新的分段
                let _ = tokio::time::timeout(Duration::from_millis(200), wake.notified()).await;
                continue;
            };
            if cancel.is_cancelled() {
                session.lock().expect("segment session").failure.get_or_insert(CoreError::Cancelled);
                wake.notify_waiters();
                return;
            }
            let started = Instant::now();
            let before = seg.downloaded;
            let url = url.as_str();
            let result = self.fetch_segment(url, source, part, &mut seg, session, counters, cancel, written).await;
            // 先在锁内更新状态，释放锁后再等待
            let retry = {
                let mut s = session.lock().expect("segment session");
                s.rates.remove(&seg.id);
                // 下载期间后半段可能被其他连接分走
                if let Some((_, end)) = s.active.remove(&seg.id) {
                    seg.end = end;
                }
                match result {
                    Ok(()) => {
                        let secs = started.elapsed().as_secs_f64().max(0.001);
                        s.completed.push_back((seg.downloaded - before) as f64 / secs);
                        while s.completed.len() > 8 {
                            s.completed.pop_front();
                        }
                        s.outstanding -= 1;
                        false
                    }
                    Err(SegmentError::NoRanges) => {
                        no_ranges.store(true, Ordering::Relaxed);
                        false
                    }
                    Err(SegmentError::Retry(e)) => {
                        seg.failures += 1;
                        if seg.failures > SEGMENT_RETRIES || seg.remaining() == 0 {
                            s.failure.get_or_insert(e);
                            false
                        } else {
                            log::debug!("{url}：分段 {} 缓慢或中断，重新连接（{e}）", seg.id);
                            if seg.remaining() >= SEGMENT_SPLIT_REMAINING && s.next_id < SEGMENT_MAX * 2 {
                                // 剩余部分对半拆开，两半都重新排队
                                let mid = seg.offset() + seg.remaining() / 2;
                                let id = s.next_id;
                                s.next_id += 1;
                                s.queue.push_back(Segment { id, start: mid, end: seg.end, downloaded: 0, failures: 0 });
                                s.outstanding += 1;
                                seg.end = mid - 1;
                            }
                            s.queue.push_back(seg);
                            true
                        }
                    }
                    Err(SegmentError::Switched) => {
                        s.queue.push_back(seg);
                        false
                    }
                    Err(SegmentError::Fatal(e)) => {
                        // 这个源返回错误状态（如 404）：还有其他源时剩余部分换源继续
                        let http_error = matches!(e, CoreError::HttpStatus { .. });
                        if http_error && s.current == source && source + 1 < s.sources.len() {
                            log::info!("{url} 返回错误（{e}），剩余部分换用 {}", s.sources[source + 1]);
                            s.current = source + 1;
                            s.queue.push_back(seg);
                        } else if http_error && s.current != source {
                            // 其他连接已经换了源
                            s.queue.push_back(seg);
                        } else {
                            s.failure.get_or_insert(e);
                        }
                        false
                    }
                }
            };
            wake.notify_waiters();
            if retry {
                tokio::time::sleep(jitter(250, 1000)).await;
            }
        }
    }

    /// 下载一个分段的剩余部分；收到的数据即使出错也会写入，重连时从断点继续。
    #[allow(clippy::too_many_arguments)]
    async fn fetch_segment(
        &self,
        url: &str,
        source: usize,
        part: &Path,
        seg: &mut Segment,
        session: &std::sync::Mutex<Session>,
        counters: &Counters,
        cancel: &CancelToken,
        written: &AtomicU64,
    ) -> std::result::Result<(), SegmentError> {
        use tokio::io::AsyncSeekExt;
        let _conn = self.connection().await;
        let (from, to) = (seg.offset(), seg.end);
        let req = self
            .http
            .raw()
            .get(url)
            .header("Range", format!("bytes={from}-{to}"))
            .header("Accept-Encoding", "identity");
        let resp = match tokio::time::timeout(REQUEST_TIMEOUT, req.send()).await {
            Err(_) => return Err(SegmentError::Retry(CoreError::InvalidData(format!("{url} 等待响应超时")))),
            Ok(Err(e)) => return Err(SegmentError::Retry(CoreError::network(url, e))),
            Ok(Ok(r)) => r,
        };
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let e = CoreError::HttpStatus { url: url.to_string(), status };
            // 404 等换源也许能解决，重连同一个源没有意义；429/5xx 可能只是暂时的
            return Err(if matches!(status, 408 | 429 | 500..=599) { SegmentError::Retry(e) } else { SegmentError::Fatal(e) });
        }
        // 必须按请求的范围返回，否则只能整个文件顺序下载
        let range_ok = status == 206
            && resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes "))
                .and_then(|v| v.split(['-', '/']).next())
                .and_then(|v| v.trim().parse::<u64>().ok())
                == Some(from);
        if !range_ok {
            return Err(SegmentError::NoRanges);
        }

        let io = |e: CoreError| SegmentError::Fatal(e);
        let mut file = tokio::fs::OpenOptions::new().write(true).open(part).await.at(part).map_err(io)?;
        file.seek(std::io::SeekFrom::Start(from)).await.at(part).map_err(io)?;
        session.lock().expect("segment session").active.insert(seg.id, (from, seg.end));
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::with_capacity(SEGMENT_FLUSH);
        let started = Instant::now();
        let mut attempt = 0u64;
        let mut last_sample = Instant::now();
        let outcome: std::result::Result<(), SegmentError> = loop {
            if cancel.is_cancelled() {
                break Err(SegmentError::Fatal(CoreError::Cancelled));
            }
            sync_end(session, seg, &mut buf);
            let room = seg.remaining().saturating_sub(buf.len() as u64);
            if room == 0 {
                break Ok(());
            }
            let chunk = match tokio::time::timeout(SEGMENT_READ_TIMEOUT, stream.next()).await {
                Err(_) => break Err(SegmentError::Retry(CoreError::InvalidData(format!("{url} 分段等待数据超时")))),
                Ok(None) => break Err(SegmentError::Retry(CoreError::InvalidData(format!("{url} 分段提前结束")))),
                Ok(Some(Err(e))) => break Err(SegmentError::Retry(CoreError::network(url, e))),
                Ok(Some(Ok(c))) => c,
            };
            let take = chunk.len().min(room as usize);
            self.http.limiter().take(take as u64).await;
            counters.net_bytes.fetch_add(take as u64, Ordering::Relaxed);
            buf.extend_from_slice(&chunk[..take]);
            attempt += take as u64;
            if let Some(a) = session.lock().expect("segment session").active.get_mut(&seg.id) {
                a.0 = seg.offset() + buf.len() as u64;
            }
            if buf.len() >= SEGMENT_FLUSH {
                sync_end(session, seg, &mut buf);
                if let Err(e) = flush_segment(&mut file, &mut buf, seg, part, counters, written).await {
                    break Err(io(e));
                }
            }
            // 每半秒记录一次速度，下载满 8 秒后与其他分段比较
            if last_sample.elapsed() >= Duration::from_millis(500) {
                last_sample = Instant::now();
                let secs = started.elapsed().as_secs_f64().max(0.001);
                let own = attempt as f64 / secs;
                let mut s = session.lock().expect("segment session");
                if s.current != source {
                    break Err(SegmentError::Switched);
                }
                s.rates.insert(seg.id, (own, Instant::now()));
                if started.elapsed() >= SEGMENT_SLOW_AFTER
                    && self.http.limiter().rate() == 0
                    && seg.remaining().saturating_sub(buf.len() as u64) >= SEGMENT_RESTART_REMAINING
                {
                    let mut others: Vec<f64> = s
                        .rates
                        .iter()
                        .filter(|(id, (_, at))| **id != seg.id && at.elapsed() <= Duration::from_secs(2))
                        .map(|(_, (r, _))| *r)
                        .collect();
                    if others.is_empty() {
                        others = s.completed.iter().copied().collect();
                    }
                    if segment_too_slow(own, &others) {
                        break Err(SegmentError::Retry(CoreError::InvalidData(format!("{url} 分段速度明显低于其他连接"))));
                    }
                }
            }
        };
        // 已经收到的数据写入文件，重连时从这里继续
        sync_end(session, seg, &mut buf);
        if let Err(e) = flush_segment(&mut file, &mut buf, seg, part, counters, written).await {
            return Err(io(e));
        }
        outcome
    }
}

/// 读取分段最新的终点（后半段可能已被其他连接分走），丢掉缓冲中超出终点的部分。
fn sync_end(session: &std::sync::Mutex<Session>, seg: &mut Segment, buf: &mut Vec<u8>) {
    if let Some((_, end)) = session.lock().expect("segment session").active.get(&seg.id) {
        seg.end = *end;
    }
    buf.truncate(seg.remaining().min(buf.len() as u64) as usize);
}

/// 把缓冲的数据写入文件，并推进分段与进度。
async fn flush_segment(
    file: &mut tokio::fs::File,
    buf: &mut Vec<u8>,
    seg: &mut Segment,
    part: &Path,
    counters: &Counters,
    written: &AtomicU64,
) -> Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    file.write_all(buf).await.at(part)?;
    let n = buf.len() as u64;
    buf.clear();
    seg.downloaded += n;
    counters.done_bytes.fetch_add(n, Ordering::Relaxed);
    written.fetch_add(n, Ordering::Relaxed);
    Ok(())
}

fn part_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    path.with_file_name(name)
}

/// 文件是否存在且（如提供）大小与 SHA1 都匹配。
pub async fn is_valid(path: &Path, sha1: Option<&str>, size: Option<u64>) -> Result<bool> {
    let meta = match tokio::fs::metadata(path).await {
        Ok(m) if m.is_file() => m,
        _ => return Ok(false),
    };
    if let Some(size) = size {
        if meta.len() != size {
            return Ok(false);
        }
    }
    match sha1 {
        None => Ok(true),
        Some(expected) => {
            let path = path.to_path_buf();
            let actual = tokio::task::spawn_blocking(move || sha1_file(&path))
                .await
                .map_err(|e| CoreError::InvalidData(e.to_string()))??;
            Ok(actual.eq_ignore_ascii_case(expected))
        }
    }
}

/// 计算文件 SHA1（阻塞调用）。
pub fn sha1_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path).at(path)?;
    let mut hasher = Sha1::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).at(path)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 并行计算多个文件的 SHA1（阻塞调用），结果与 `paths` 一一对应，读不了的文件为 `None`。
///
/// 结果按「路径 + 大小 + 修改时间」记在内存里：检查 Mod 更新、解析前置时会反复对同一批文件求哈希，
/// 没有变化的文件不再重新读取。
pub fn sha1_files(paths: &[PathBuf]) -> Vec<Option<String>> {
    type Seen = HashMap<PathBuf, (u64, u128, String)>;
    static SEEN: std::sync::OnceLock<std::sync::Mutex<Seen>> = std::sync::OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    let hash_one = |path: &PathBuf| -> Option<String> {
        let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
        let key = (meta.len(), VerifyCache::stamp(&meta));
        if key.1 != 0 {
            if let Some((len, stamp, sha1)) = seen.lock().ok()?.get(path) {
                if (*len, *stamp) == key {
                    return Some(sha1.clone());
                }
            }
        }
        let sha1 = sha1_file(path).ok()?;
        if let Ok(mut s) = seen.lock() {
            // 记录只在进程内有效；数量异常多时清空，避免无限增长
            if s.len() > 20_000 {
                s.clear();
            }
            s.insert(path.clone(), (key.0, key.1, sha1.clone()));
        }
        Some(sha1)
    };
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8).min(paths.len());
    if threads <= 1 {
        return paths.iter().map(hash_one).collect();
    }
    let next = AtomicUsize::new(0);
    let mut out: Vec<Option<String>> = vec![None; paths.len()];
    let done: Vec<(usize, Option<String>)> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = paths.get(i) else { break };
                        mine.push((i, hash_one(path)));
                    }
                    mine
                })
            })
            .collect();
        workers.into_iter().flat_map(|w| w.join().unwrap_or_default()).collect()
    });
    for (i, h) in done {
        out[i] = h;
    }
    out
}

pub fn sha1_bytes(data: &[u8]) -> String {
    hex::encode(Sha1::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn verify_cache_skips_unchanged_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.jar");
        std::fs::write(&path, b"library").unwrap();
        let sha1 = sha1_bytes(b"library");
        let cache = Arc::new(VerifyCache::load(dir.path().join(".rcl-verified")));
        let d = Downloader::new(HttpClient::new(crate::download::DownloadSource::Official).unwrap(), 4).with_verify_cache(cache.clone());
        let task = DownloadTask::new("http://127.0.0.1:9/never", &path).sha1(Some(sha1.clone())).size(Some(7));
        assert!(d.is_valid_cached(&task).await.unwrap());
        cache.save();
        // 重新读取记录：没有变化的文件直接通过
        let cache2 = VerifyCache::load(dir.path().join(".rcl-verified"));
        let meta = std::fs::metadata(&path).unwrap();
        assert!(cache2.known(&path, &meta, &sha1));
        // 内容被改动（修改时间变化）后不再信任记录
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, b"libraryX").unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert!(!cache2.known(&path, &meta, &sha1));
        let d2 = Downloader::new(HttpClient::new(crate::download::DownloadSource::Official).unwrap(), 4).with_verify_cache(Arc::new(cache2));
        let task = DownloadTask { size: None, ..task };
        assert!(!d2.is_valid_cached(&task).await.unwrap());
    }

    /// 本地 HTTP 服务：支持 Range，每个连接限速（模拟单连接很慢的网络）；路径为 /bad 时返回 404。
    async fn serve(data: Arc<Vec<u8>>, per_conn_bps: usize) -> (String, Arc<AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let conns = Arc::new(AtomicUsize::new(0));
        let c = conns.clone();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let data = data.clone();
                c.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut b = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = sock.read(&mut b).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&b[..n]);
                    }
                    let text = String::from_utf8_lossy(&req).to_string();
                    if text.starts_with("GET /bad") {
                        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
                        return;
                    }
                    // /plain：不支持分段，总是返回整个文件
                    let range = if text.starts_with("GET /plain") {
                        None
                    } else {
                        text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_string))
                    };
                    let partial = range.is_some();
                    let (start, end) = match range {
                        Some(r) => {
                            let (a, b) = r.trim().split_once('-').unwrap();
                            let a: usize = a.parse().unwrap();
                            let b: usize = if b.is_empty() { data.len() - 1 } else { b.parse().unwrap() };
                            (a, b.min(data.len() - 1))
                        }
                        None => (0, data.len() - 1),
                    };
                    let head = if partial {
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\n\r\n",
                            end - start + 1,
                            data.len()
                        )
                    } else {
                        format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", data.len())
                    };
                    if sock.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    for chunk in data[start..=end].chunks(per_conn_bps / 20) {
                        if sock.write_all(chunk).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                });
            }
        });
        (format!("http://{addr}"), conns)
    }

    #[tokio::test]
    async fn segmented_download_uses_multiple_connections() {
        use crate::download::DownloadSource;
        // 17MB：切成 3 个分段
        let data: Arc<Vec<u8>> = Arc::new((0..17 * 1024 * 1024u32).map(|i| (i * 7 % 251) as u8).collect());
        let sha1 = sha1_bytes(&data);
        // 每个连接 8MB/s：单线程需要 2 秒多
        let (base, conns) = serve(data.clone(), 8 * 1024 * 1024).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        let d = Downloader::new(HttpClient::new(DownloadSource::Official).unwrap(), 64);
        let task = DownloadTask::new(format!("{base}/file"), &path).sha1(Some(sha1.clone())).size(Some(data.len() as u64));
        let started = Instant::now();
        d.download_all(vec![task], Arc::new(|_| {}), &CancelToken::new()).await.unwrap();
        let took = started.elapsed();
        assert_eq!(std::fs::read(&path).unwrap(), *data);
        assert_eq!(conns.load(Ordering::Relaxed), 3, "应当每个分段一个连接");
        assert!(took < Duration::from_millis(1800), "分段下载应快于单线程：{took:?}");
        // 连接全部归还连接池
        assert_eq!(d.connections.available_permits(), 64);
    }

    #[tokio::test]
    async fn segmented_download_moves_to_next_source_and_falls_back_without_ranges() {
        let data: Arc<Vec<u8>> = Arc::new((0..5 * 1024 * 1024u32).map(|i| (i % 253) as u8).collect());
        let (base, _) = serve(data.clone(), 64 * 1024 * 1024).await;
        let dir = tempfile::tempdir().unwrap();
        let d = Downloader::new(HttpClient::new(crate::download::DownloadSource::Official).unwrap(), 64);
        for (name, sources) in [
            // 第一个源返回 404，换第二个源
            ("a.bin", vec![format!("{base}/bad"), format!("{base}/good")]),
            // 不支持分段的源改为顺序下载
            ("b.bin", vec![format!("{base}/plain")]),
        ] {
            let path = dir.path().join(name);
            let task = DownloadTask::new("x", &path).sha1(Some(sha1_bytes(&data))).size(Some(data.len() as u64));
            let counters = Arc::new(Counters::default());
            counters.total_bytes.store(data.len() as u64, Ordering::Relaxed);
            d.download_from_sources(&task, &sources, &counters, &CancelToken::new(), true).await.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), *data, "{name}");
            assert_eq!(counters.done_bytes.load(Ordering::Relaxed), data.len() as u64, "{name} 进度不应重复计算");
        }
    }

    #[tokio::test]
    async fn unknown_size_single_file_is_probed() {
        let data: Arc<Vec<u8>> = Arc::new((0..9 * 1024 * 1024u32).map(|i| (i % 241) as u8).collect());
        let (base, conns) = serve(data.clone(), 64 * 1024 * 1024).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.bin");
        let d = Downloader::new(HttpClient::new(crate::download::DownloadSource::Official).unwrap(), 64);
        let task = DownloadTask::new(format!("{base}/file"), &path);
        d.download_all(vec![task], Arc::new(|_| {}), &CancelToken::new()).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *data);
        // 1 次探测 + 2 个分段
        assert_eq!(conns.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn fallback_urls_are_tried_after_the_primary() {
        let data: Arc<Vec<u8>> = Arc::new((0..6 * 1024 * 1024u32).map(|i| (i % 239) as u8).collect());
        let (base, _) = serve(data.clone(), 64 * 1024 * 1024).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.bin");
        let d = Downloader::new(HttpClient::new(crate::download::DownloadSource::Official).unwrap(), 8);
        let task = DownloadTask::new(format!("{base}/bad"), &path)
            .with_fallbacks(&[format!("{base}/good")])
            .sha1(Some(sha1_bytes(&data)))
            .size(Some(data.len() as u64));
        d.download_all(vec![task], Arc::new(|_| {}), &CancelToken::new()).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *data);
    }

    #[tokio::test]
    async fn idle_connections_take_over_part_of_a_slow_segment() {
        use crate::download::DownloadSource;
        // 4MB 只有一个分段；每个连接 1MB/s，单个连接需要 4 秒
        let data: Arc<Vec<u8>> = Arc::new((0..4 * 1024 * 1024u32).map(|i| (i * 13 % 247) as u8).collect());
        let (base, conns) = serve(data.clone(), 1024 * 1024).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.bin");
        let d = Downloader::new(HttpClient::new(DownloadSource::Official).unwrap(), 64);
        let task = DownloadTask::new(format!("{base}/file"), &path).sha1(Some(sha1_bytes(&data))).size(Some(data.len() as u64));
        let progress = Arc::new(std::sync::Mutex::new(Progress::default()));
        let p = progress.clone();
        let started = Instant::now();
        d.download_all(vec![task], Arc::new(move |x| *p.lock().unwrap() = x), &CancelToken::new()).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *data);
        assert!(conns.load(Ordering::Relaxed) > 1, "空闲连接应当分担");
        assert!(started.elapsed() < Duration::from_millis(3000), "{:?}", started.elapsed());
        // 分担的部分不重复计入进度
        assert_eq!(progress.lock().unwrap().done_bytes, data.len() as u64);
        assert_eq!(d.connections.available_permits(), 64);
    }

    #[tokio::test]
    async fn slow_official_source_switches_to_mirror_and_keeps_progress() {
        use crate::download::DownloadSource;
        let data: Arc<Vec<u8>> = Arc::new((0..6 * 1024 * 1024u32).map(|i| (i % 233) as u8).collect());
        // 官方源每个连接 32KB/s（整个文件要三分钟），镜像很快
        let (slow, _) = serve(data.clone(), 32 * 1024).await;
        let (fast, fast_conns) = serve(data.clone(), 64 * 1024 * 1024).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.jar");
        let http = HttpClient::new(DownloadSource::Auto).unwrap();
        assert!(http.checks_slowness());
        let d = Downloader::new(http, 64);
        let task = DownloadTask::new("x", &path).sha1(Some(sha1_bytes(&data))).size(Some(data.len() as u64));
        let counters = Arc::new(Counters::default());
        let started = Instant::now();
        d.download_from_sources(&task, &[format!("{slow}/file"), format!("{fast}/file")], &counters, &CancelToken::new(), false)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *data);
        assert!(started.elapsed() < Duration::from_secs(10), "应当换用镜像：{:?}", started.elapsed());
        // 已经从官方源下载的部分保留，镜像只接着下载剩余部分
        assert!(fast_conns.load(Ordering::Relaxed) >= 1, "镜像连接数 {}", fast_conns.load(Ordering::Relaxed));
        assert_eq!(counters.done_bytes.load(Ordering::Relaxed), data.len() as u64);
        // 之后的文件优先使用镜像
        assert!(!d.http.checks_slowness());
    }

    #[test]
    fn segments_and_slow_rule() {
        let mb = 1024 * 1024;
        assert_eq!(initial_segments(4 * mb), vec![(0, 4 * mb - 1)]);
        let segs = initial_segments(17 * mb);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].0, 0);
        assert_eq!(segs.last().unwrap().1, 17 * mb - 1);
        assert!(segs.windows(2).all(|w| w[0].1 + 1 == w[1].0));
        let k = 1024.0;
        // 比其他分段的中位数慢 4 倍以上
        assert!(segment_too_slow(100.0 * k, &[500.0 * k, 600.0 * k, 700.0 * k]));
        // 都被同一个源限速：不重连
        assert!(!segment_too_slow(40.0 * k, &[45.0 * k, 50.0 * k]));
        // 很慢，且有一个分段明显更快
        assert!(segment_too_slow(30.0 * k, &[60.0 * k, 200.0 * k]));
        // 没有可比较的分段
        assert!(!segment_too_slow(1.0, &[]));
        assert!(!segment_too_slow(400.0 * k, &[500.0 * k, 600.0 * k]));
    }

    /// 联网测试：分块下载与单线程下载同一个大文件，对比耗时并校验 SHA1。
    #[tokio::test]
    #[ignore]
    async fn split_download_real_file() {
        use crate::download::DownloadSource;
        // Minecraft 1.20.1 客户端（约 23MB）
        let url = "https://piston-data.mojang.com/v1/objects/0c3ec587af28e5a785c0b4a7b8a30f9a8f78f838/client.jar";
        let sha1 = "0c3ec587af28e5a785c0b4a7b8a30f9a8f78f838";
        let size = 23028853;
        let dir = tempfile::tempdir().unwrap();
        for (name, split) in [("分块", true), ("单线程", false)] {
            let d = Downloader::new(HttpClient::new(DownloadSource::Official).unwrap(), 64);
            let path = dir.path().join(format!("{split}.jar"));
            let task = DownloadTask::new(url, &path).sha1(Some(sha1)).size(Some(size));
            let task = if split { task } else { DownloadTask { size: None, ..task } };
            let started = Instant::now();
            d.download_all(vec![task], Arc::new(|_| {}), &CancelToken::new()).await.unwrap();
            println!("{name}：{:?}", started.elapsed());
            assert_eq!(sha1_file(&path).unwrap(), sha1);
        }
    }

    #[test]
    fn shared_verify_cache_lives_only_while_used() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".rcl-verified");
        let a = VerifyCache::shared(file.clone());
        let b = VerifyCache::shared(file.clone());
        assert!(Arc::ptr_eq(&a, &b));
        let weak = Arc::downgrade(&a);
        drop((a, b));
        assert!(weak.upgrade().is_none(), "没有任务使用时应当释放");
        let _ = VerifyCache::shared(file);
    }

    #[test]
    fn hashes_many_files_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for i in 0..40 {
            let p = dir.path().join(format!("{i}.bin"));
            std::fs::write(&p, format!("file {i}")).unwrap();
            paths.push(p);
        }
        paths.push(dir.path().join("missing.bin"));
        paths.push(dir.path().to_path_buf());
        let hashes = sha1_files(&paths);
        assert_eq!(hashes.len(), 42);
        for (i, h) in hashes.iter().take(40).enumerate() {
            assert_eq!(h.as_deref(), Some(sha1_bytes(format!("file {i}").as_bytes()).as_str()));
        }
        assert!(hashes[40].is_none() && hashes[41].is_none());
        // 内容变化（大小不同）后重新计算，不使用旧记录
        std::fs::write(&paths[0], b"changed content").unwrap();
        assert_eq!(sha1_files(&paths[..1])[0].as_deref(), Some(sha1_bytes(b"changed content").as_str()));
    }

    /// 本地 HTTP 服务：每次请求都返回同样的内容，记录收到的请求数。
    async fn count_requests(body: &'static [u8]) -> (String, Arc<AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let h = h.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut b = [0u8; 1024];
                    loop {
                        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                            let n = sock.read(&mut b).await.unwrap_or(0);
                            if n == 0 {
                                return;
                            }
                            req.extend_from_slice(&b[..n]);
                        }
                        req.clear();
                        h.fetch_add(1, Ordering::Relaxed);
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                        if sock.write_all(head.as_bytes()).await.is_err() || sock.write_all(body).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    #[tokio::test]
    async fn present_files_are_skipped_without_requests() {
        let (base, hits) = count_requests(b"data").await;
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(VerifyCache::load(dir.path().join(".rcl-verified")));
        let d = Downloader::new(HttpClient::new(crate::download::DownloadSource::Official).unwrap(), 8).with_verify_cache(cache);
        let sha1 = sha1_bytes(b"data");
        let tasks = |with_hash: bool| -> Vec<DownloadTask> {
            (0..30)
                .map(|i| {
                    DownloadTask::new(format!("{base}/{i}"), dir.path().join(format!("{i}.bin")))
                        .sha1(with_hash.then(|| sha1.clone()))
                        .size(Some(4))
                })
                .collect()
        };
        let last = Arc::new(std::sync::Mutex::new(Progress::default()));
        let l = last.clone();
        let progress: ProgressFn = Arc::new(move |p| *l.lock().unwrap() = p);
        // 第一次：全部下载
        d.download_all(tasks(true), progress.clone(), &CancelToken::new()).await.unwrap();
        assert_eq!(hits.load(Ordering::Relaxed), 30);
        // 第二次：文件都在且有校验记录，不发请求，进度照常报告为全部完成
        d.download_all(tasks(true), progress.clone(), &CancelToken::new()).await.unwrap();
        d.download_all(tasks(false), progress.clone(), &CancelToken::new()).await.unwrap();
        assert_eq!(hits.load(Ordering::Relaxed), 30);
        let p = last.lock().unwrap().clone();
        assert_eq!((p.total_files, p.done_files, p.failed_files, p.done_bytes, p.total_bytes), (30, 30, 0, 120, 120));
        // 文件被改动或删除后只重新下载那一个
        std::fs::write(dir.path().join("3.bin"), b"xxxxx").unwrap();
        std::fs::remove_file(dir.path().join("7.bin")).unwrap();
        d.download_all(tasks(true), progress, &CancelToken::new()).await.unwrap();
        assert_eq!(hits.load(Ordering::Relaxed), 32);
        assert_eq!(std::fs::read(dir.path().join("3.bin")).unwrap(), b"data");
        assert!(!dir.path().join("3.bin.part").exists());
    }

    #[tokio::test]
    async fn validity_check() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        assert!(!is_valid(&p, None, None).await.unwrap());
        std::fs::write(&p, b"hello").unwrap();
        let h = sha1_bytes(b"hello");
        assert_eq!(h, "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d");
        assert!(is_valid(&p, Some(&h), Some(5)).await.unwrap());
        assert!(!is_valid(&p, Some(&h), Some(6)).await.unwrap());
        assert!(!is_valid(&p, Some("0000"), None).await.unwrap());
        assert_eq!(sha1_file(&p).unwrap(), h);
    }

    #[test]
    fn tail_restart_rule() {
        let s = Duration::from_secs;
        // 收尾阶段、超过 6 秒、低于 32KB/s：重新连接
        assert!(tail_too_slow(4, s(8), 40 * 1024, 800 * 1024));
        // 还有很多文件在下载：带宽被分摊，慢是正常的
        assert!(!tail_too_slow(500, s(30), 1024, 800 * 1024));
        // 刚开始下载
        assert!(!tail_too_slow(4, s(3), 0, 800 * 1024));
        // 速度正常
        assert!(!tail_too_slow(4, s(8), 8 * 1024 * 1024, 20 * 1024 * 1024));
        // 已经下完
        assert!(!tail_too_slow(4, s(8), 1024, 1024));
    }

    #[test]
    fn part_suffix() {
        assert_eq!(
            part_path(Path::new("/a/b/c.jar")),
            PathBuf::from("/a/b/c.jar.part")
        );
    }
}
