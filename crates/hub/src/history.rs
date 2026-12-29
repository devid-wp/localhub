//! Single writer for both resolutions. No SQLite calls run on the HTTP runtime.
use super::{
    Store,
    devices::{self, Record, Records},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use localhub_core::{Error, Snapshot, now_ms};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use uuid::Uuid;

const NAMES: [&str; 14] = [
    "cpu_percent",
    "ram_used_bytes",
    "swap_used_bytes",
    "root_available_bytes",
    "load_1m",
    "memory_some_10s",
    "io_some_10s",
    "rx_bps",
    "tx_bps",
    "read_bps",
    "write_bps",
    "gpu_percent",
    "cpu_celsius",
    "battery_percent",
];
const N: usize = NAMES.len();
type Values = [Option<f64>; N];
fn sum(mut values: impl Iterator<Item = Option<u64>>) -> Option<f64> {
    let first = values.next()??;
    values
        .try_fold(first, |n, v| n.checked_add(v?))
        .map(|v| v as f64)
}
fn values(snapshot: &Snapshot) -> Values {
    let a = snapshot.advanced.as_ref();
    let used =
        |c: &localhub_core::Capacity| Some(c.total_bytes.checked_sub(c.available_bytes)? as f64);
    let net = a.and_then(|x| x.interfaces.as_ref());
    let disk = a.and_then(|x| x.disks.as_ref());
    [
        snapshot.cpu_percent,
        snapshot.ram.as_ref().and_then(used),
        snapshot.swap.as_ref().and_then(used),
        snapshot
            .root_disk
            .as_ref()
            .map(|c| c.available_bytes as f64),
        a.and_then(|x| x.load).map(|l| l[0]),
        a.and_then(|x| x.memory_psi.as_ref()?.some).map(|p| p[0]),
        a.and_then(|x| x.io_psi.as_ref()?.some).map(|p| p[0]),
        net.and_then(|v| sum(v.iter().map(|i| i.rx_bps))),
        net.and_then(|v| sum(v.iter().map(|i| i.tx_bps))),
        disk.and_then(|v| sum(v.iter().map(|d| d.read_bps))),
        disk.and_then(|v| sum(v.iter().map(|d| d.write_bps))),
        a.and_then(|x| x.graphics.as_ref()?.iter().filter_map(|g| g.percent).max())
            .or_else(|| {
                snapshot
                    .nvidia
                    .as_ref()?
                    .iter()
                    .filter_map(|g| g.utilization_percent)
                    .max()
            })
            .map(f64::from),
        a.and_then(|x| {
            x.temperatures
                .as_ref()?
                .iter()
                .map(|t| t.celsius)
                .reduce(f64::max)
        }),
        a.and_then(|x| x.batteries.as_ref()?.iter().filter_map(|b| b.percent).min())
            .map(f64::from),
    ]
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Bucket {
    samples: u64,
    sums: [f64; N],
    counts: [u64; N],
}
impl Bucket {
    fn add(&mut self, values: Values) {
        self.samples += 1;
        for (i, v) in values.into_iter().enumerate() {
            if let Some(v) = v {
                self.sums[i] += v;
                self.counts[i] += 1;
            }
        }
    }
    fn merge(&mut self, other: &Self) {
        self.samples = self.samples.saturating_add(other.samples);
        for i in 0..N {
            self.sums[i] += other.sums[i];
            self.counts[i] = self.counts[i].saturating_add(other.counts[i]);
        }
    }
    fn point(&self, at_ms: u64) -> Point {
        Point {
            at_ms,
            samples: self.samples,
            mean: NAMES
                .into_iter()
                .enumerate()
                .map(|(i, k)| {
                    (
                        k,
                        (self.counts[i] > 0).then(|| self.sums[i] / self.counts[i] as f64),
                    )
                })
                .collect(),
        }
    }
}
#[derive(Serialize)]
pub struct Point {
    at_ms: u64,
    samples: u64,
    mean: BTreeMap<&'static str, Option<f64>>,
}

#[derive(Clone, Copy)]
struct Config {
    tiers: [(u64, u64); 2],
    flush: Duration,
}
fn setting(key: &str, default: u64, min: u64, max: u64) -> Result<u64, Error> {
    let value = match std::env::var(key) {
        Ok(v) => v.parse()?,
        Err(std::env::VarError::NotPresent) => default,
        Err(e) => return Err(e.into()),
    };
    if !(min..=max).contains(&value) {
        return Err(format!("{key} must be {min}..={max}").into());
    }
    Ok(value)
}
impl Config {
    fn load() -> Result<Self, Error> {
        let fine = setting("LOCALHUB_FINE_SECS", 60, 10, 3600)?;
        let coarse = setting("LOCALHUB_COARSE_SECS", 300, fine + 1, 86400)?;
        let fine_hours = setting("LOCALHUB_FINE_HOURS", 24, 1, 720)?;
        let coarse_hours = setting("LOCALHUB_COARSE_HOURS", 168, fine_hours, 8760)?;
        Ok(Self {
            tiers: [
                (fine, fine_hours * 3600000),
                (coarse, coarse_hours * 3600000),
            ],
            flush: Duration::from_secs(setting("LOCALHUB_FLUSH_SECS", 60, 5, 300)?),
        })
    }
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Range {
    step: Option<u64>,
    from_ms: Option<u64>,
    to_ms: Option<u64>,
    limit: Option<usize>,
}
struct Window {
    step: u64,
    start: u64,
    end: u64,
    limit: usize,
}
impl Range {
    fn window(self, config: Config, now: u64) -> Option<Window> {
        let step = self.step.unwrap_or(config.tiers[0].0);
        let retention = if step == 0 {
            86400000
        } else {
            config.tiers.iter().find(|t| t.0 == step)?.1
        };
        let end = self.to_ms.unwrap_or(now);
        let start = self
            .from_ms
            .unwrap_or(end.saturating_sub(retention.min(7 * 86400000)));
        let limit = self.limit.unwrap_or(120);
        if end > now || end < start || end - start > 31 * 86400000 || !(1..=360).contains(&limit) {
            return None;
        }
        Some(Window {
            step,
            start: start.max(now.saturating_sub(retention)),
            end,
            limit,
        })
    }
}

type Pending = BTreeMap<(Uuid, u64, u64), Bucket>;
#[derive(Default)]
struct Buffers {
    recent: BTreeMap<Uuid, VecDeque<(u64, Values)>>,
    pending: Pending,
}
impl Buffers {
    fn push(&mut self, id: Uuid, at: u64, v: Values, config: Config) -> bool {
        if self.recent.len() >= 256
            && !self.recent.contains_key(&id)
            && let Some((&old, _)) = self
                .recent
                .iter()
                .min_by_key(|(_, q)| q.back().map(|p| p.0))
        {
            self.recent.remove(&old);
        }
        let q = self.recent.entry(id).or_default();
        if q.len() >= 120 {
            q.pop_front();
        }
        q.push_back((at, v));
        let mut accepted = true;
        for (step, _) in config.tiers {
            let width = step * 1000;
            let key = (id, step, at - at % width);
            if self.pending.len() >= 4096 && !self.pending.contains_key(&key) {
                accepted = false;
                continue;
            }
            self.pending.entry(key).or_default().add(v);
        }
        accepted
    }
    fn query(&self, db: Option<&Connection>, id: Uuid, w: Window) -> Result<Vec<Point>, Error> {
        if w.start > w.end {
            return Ok(vec![]);
        }
        if w.step == 0 {
            let mut result: Vec<_> = self
                .recent
                .get(&id)
                .into_iter()
                .flatten()
                .rev()
                .filter(|(at, _)| (w.start..=w.end).contains(at))
                .take(w.limit)
                .map(|(at, v)| {
                    let mut b = Bucket::default();
                    b.add(*v);
                    b.point(*at)
                })
                .collect();
            result.reverse();
            return Ok(result);
        }
        let db = db.ok_or("history unavailable")?;
        let mut statement = db.prepare(
            "SELECT at,data FROM aggregates
             WHERE device=? AND step=? AND at BETWEEN ? AND ? ORDER BY at DESC LIMIT ?",
        )?;
        let mut rows = statement.query(params![
            id.to_string(),
            w.step as i64,
            w.start as i64,
            w.end as i64,
            w.limit as i64
        ])?;
        let mut result = BTreeMap::<u64, Bucket>::new();
        while let Some(row) = rows.next()? {
            result.insert(
                row.get::<_, i64>(0)?.try_into()?,
                serde_json::from_str(&row.get::<_, String>(1)?)?,
            );
        }
        for ((_, _, at), b) in self
            .pending
            .range((id, w.step, w.start)..=(id, w.step, w.end))
        {
            result.entry(*at).or_default().merge(b);
        }
        let skip = result.len().saturating_sub(w.limit);
        Ok(result
            .into_iter()
            .skip(skip)
            .map(|(at, b)| b.point(at))
            .collect())
    }
}

fn open(path: &std::path::Path) -> Result<Connection, Error> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if path.try_exists()? && !path.symlink_metadata()?.is_file() {
        return Err("invalid history database path".into());
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_millis(500))?;
    db.execute_batch("PRAGMA cache_size=-512;
CREATE TABLE IF NOT EXISTS aggregates(device TEXT,step INTEGER,at INTEGER,data TEXT NOT NULL,PRIMARY KEY(device,step,at)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS expiry ON aggregates(step,at);")?;
    devices::migrate(&db)?;
    Ok(db)
}

#[cfg(test)]
fn flush(
    db: &mut Connection,
    pending: &mut Pending,
    config: Config,
    now: u64,
) -> Result<(), Error> {
    flush_all(db, pending, &Records::new(), config, now)
}

fn flush_all(
    db: &mut Connection,
    pending: &mut Pending,
    records: &Records,
    config: Config,
    now: u64,
) -> Result<(), Error> {
    let tx = db.transaction()?;
    {
        let mut read =
            tx.prepare_cached("SELECT data FROM aggregates WHERE device=? AND step=? AND at=?")?;
        let mut write = tx.prepare_cached("INSERT OR REPLACE INTO aggregates VALUES(?,?,?,?)")?;
        for (&(id, step, at), delta) in pending.iter() {
            let key = id.to_string();
            let previous: Option<String> = read
                .query_row(params![key, step as i64, at as i64], |r| r.get(0))
                .optional()?;
            let mut total = delta.clone();
            if let Some(json) = previous {
                total.merge(&serde_json::from_str(&json)?);
            }
            write.execute(params![
                key,
                step as i64,
                at as i64,
                serde_json::to_string(&total)?
            ])?;
        }
    }
    let max_retention = config
        .tiers
        .iter()
        .map(|(_, age)| *age)
        .max()
        .unwrap_or_default();
    tx.execute(
        "DELETE FROM aggregates WHERE at<? AND step NOT IN (?,?)",
        params![
            now.saturating_sub(max_retention) as i64,
            config.tiers[0].0 as i64,
            config.tiers[1].0 as i64,
        ],
    )?;
    for (step, retention) in config.tiers {
        tx.execute(
            "DELETE FROM aggregates WHERE step=? AND at<?",
            params![step as i64, now.saturating_sub(retention) as i64],
        )?;
    }

    for (&id, record) in records {
        devices::write_sample(&tx, id, record)?;
    }
    if !records.is_empty() {
        devices::prune(&tx)?;
    }
    tx.commit()?;
    pending.clear();
    Ok(())
}

enum Message {
    Sample(Uuid, u64, Values),
    Read(Uuid, Window, oneshot::Sender<Result<Vec<Point>, Error>>),
    Edit(Uuid, Option<Record>, oneshot::Sender<Result<(), Error>>),
    Shutdown(oneshot::Sender<()>),
}
#[derive(Clone)]
pub struct History {
    tx: mpsc::SyncSender<Message>,
    config: Config,
    healthy: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    dirty: Arc<Mutex<Records>>,
    last_commit_ms: Arc<AtomicU64>,
    storage_errors: Arc<AtomicU64>,
}
impl History {
    pub fn ready(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }

    pub fn validate_config() -> Result<(), Error> {
        Config::load().map(|_| ())
    }
    pub async fn start(path: PathBuf) -> Result<(Self, Records), Error> {
        let config = Config::load()?;
        let (tx, rx) = mpsc::sync_channel(512);
        let healthy = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let last_commit_ms = Arc::new(AtomicU64::new(0));
        let storage_errors = Arc::new(AtomicU64::new(0));
        let dirty = Arc::new(Mutex::new(Records::new()));
        let (startup_tx, startup_rx) = oneshot::channel();
        let instance = Self {
            tx,
            config,
            healthy: healthy.clone(),
            dropped: dropped.clone(),
            dirty: dirty.clone(),
            last_commit_ms: last_commit_ms.clone(),
            storage_errors: storage_errors.clone(),
        };
        std::thread::Builder::new()
            .name("history".into())
            .spawn(move || {
                let startup = open(&path).and_then(|db| Ok((devices::load(&db)?, db)));
                let mut db = match startup {
                    Ok((rows, db)) => {
                        let _ = startup_tx.send(rows);
                        Some(db)
                    }
                    Err(_) => {
                        let _ = startup_tx.send(Records::new());
                        None
                    }
                };
                let mut data = Buffers::default();
                let mut next = Instant::now();
                let mut maintenance = Instant::now();
                let mut warned = false;
                loop {
                    if Instant::now() >= next {
                        let records = std::mem::take(&mut *dirty.lock().unwrap());
                        if db.is_none() || Instant::now() >= maintenance
                            || !data.pending.is_empty() || !records.is_empty()
                        {
                            let result = (|| -> Result<(), Error> {
                                if db.is_none() {
                                    db = Some(open(&path)?);
                                }
                                flush_all(
                                    db.as_mut().ok_or("database unavailable")?,
                                    &mut data.pending, &records, config, now_ms(),
                                )
                            })();
                            healthy.store(result.is_ok(), Ordering::Relaxed);
                            if result.is_ok() {
                                maintenance = Instant::now() + config.flush.max(Duration::from_secs(60));
                                last_commit_ms.store(now_ms(), Ordering::Relaxed);
                                warned = false;
                            } else {
                                storage_errors.fetch_add(1, Ordering::Relaxed);
                                let mut incoming = dirty.lock().unwrap();
                                for (id, record) in records {
                                    if incoming.len() < 768 {
                                        incoming.entry(id).or_insert(record);
                                    }
                                }
                                if !warned {
                                    eprintln!("History or registry storage unavailable. Retrying at the next batch.");
                                    warned = true;
                                }
                                db = None;
                            }
                        }
                        next = Instant::now() + config.flush;
                    }
                    match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                        Ok(Message::Sample(id, at, v)) => {
                            if !data.push(id, at, v, config) {
                                dropped.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Ok(Message::Read(id, w, reply)) => {
                            let result = data.query(db.as_ref(), id, w);
                            if result.is_err() && db.is_some() {
                                healthy.store(false, Ordering::Relaxed);
                                storage_errors.fetch_add(1, Ordering::Relaxed);
                            }
                            let _ = reply.send(result);
                        }
                        Ok(Message::Edit(id, record, reply)) => {
                            let result = (|| -> Result<(), Error> {
                                let db = db.as_ref().ok_or("registry storage unavailable")?;
                                if let Some(record) = record {
                                    devices::write(db, id, &record)?;
                                } else {
                                    db.execute(
                                        "DELETE FROM device_registry WHERE id=?",
                                        [id.to_string()],
                                    )?;
                                }
                                dirty.lock().unwrap().remove(&id);
                                Ok(())
                            })();
                            if result.is_err() {
                                storage_errors.fetch_add(1, Ordering::Relaxed);
                            }
                            let _ = reply.send(result);
                        }
                        Ok(Message::Shutdown(reply)) => {
                            let records = std::mem::take(&mut *dirty.lock().unwrap());
                            if db.or_else(|| open(&path).ok()).is_none_or(|mut db| {
                                flush_all(&mut db, &mut data.pending, &records, config, now_ms())
                                    .is_err()
                            }) {
                                eprintln!("Final history or registry batch failed");
                            }
                            let _ = reply.send(());
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok((instance, startup_rx.await?))
    }

    pub fn queue_device(&self, id: Uuid, record: Record) {
        let mut dirty = self.dirty.lock().unwrap();
        if dirty.len() < 768 || dirty.contains_key(&id) {
            dirty.insert(id, record);
        } else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub async fn edit_device(&self, id: Uuid, record: Option<Record>) -> Result<(), StatusCode> {
        let (tx, rx) = oneshot::channel();
        let unavailable = StatusCode::SERVICE_UNAVAILABLE;
        self.tx
            .try_send(Message::Edit(id, record, tx))
            .map_err(|_| unavailable)?;
        rx.await.map_err(|_| unavailable)?.map_err(|_| unavailable)
    }

    pub fn record(&self, s: &Snapshot, at: u64) {
        if self
            .tx
            .try_send(Message::Sample(s.device_id, at, values(s)))
            .is_err()
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        let drained = async {
            let mut message = Message::Shutdown(tx);
            loop {
                match self.tx.try_send(message) {
                    Ok(()) => break,
                    Err(mpsc::TrySendError::Full(next)) => {
                        message = next;
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => return,
                }
            }
            let _ = rx.await;
        };
        if tokio::time::timeout(Duration::from_secs(3), drained)
            .await
            .is_err()
        {
            eprintln!("Timed out draining history and registry storage");
        }
    }
}
pub async fn status(State(store): State<Store>) -> Json<serde_json::Value> {
    let db = store.read().await;
    let h = &db.history;
    Json(serde_json::json!({
        "lan": db.lan,
        "storage": h.ready(),
        "storage_errors": h.storage_errors.load(Ordering::Relaxed),
        "last_commit_ms": Some(h.last_commit_ms.load(Ordering::Relaxed)).filter(|ms| *ms != 0),
        "tls": db.tls_dates,
        "dropped": h.dropped.load(Ordering::Relaxed),
        "tiers": h.config.tiers,
        "flush_secs": h.config.flush.as_secs()
    }))
}
pub async fn query(
    State(store): State<Store>,
    Path(id): Path<Uuid>,
    Query(range): Query<Range>,
) -> Result<Json<Vec<Point>>, StatusCode> {
    let history = store.read().await.history.clone();
    history.points(id, range).await
}

impl History {
    pub(super) async fn points(
        &self,
        id: Uuid,
        range: Range,
    ) -> Result<Json<Vec<Point>>, StatusCode> {
        let w = range
            .window(self.config, now_ms())
            .ok_or(StatusCode::BAD_REQUEST)?;
        let (tx, rx) = oneshot::channel();
        let unavailable = StatusCode::SERVICE_UNAVAILABLE;
        self.tx
            .try_send(Message::Read(id, w, tx))
            .map_err(|_| unavailable)?;
        let points = tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .map_err(|_| unavailable)?
            .map_err(|_| unavailable)?
            .map_err(|_| unavailable)?;
        Ok(Json(points))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config() -> Config {
        Config {
            tiers: [(60, 3600000), (300, 7200000)],
            flush: Duration::from_secs(60),
        }
    }
    #[test]
    fn recovery_retention_and_nulls() {
        let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let mut db = open(&path).unwrap();
        let mut data = Buffers::default();
        let config = config();
        let id = Uuid::new_v4();
        let now = 9000000;
        let mut v = [None; N];
        v[0] = Some(20.);
        data.push(id, now, v, config);
        flush(&mut db, &mut data.pending, config, now).unwrap();
        drop(db);
        let mut db = open(&path).unwrap();
        v[0] = Some(40.);
        v[1] = Some(100.);
        data.push(id, now + 1, v, config);
        let read = |step, db: &Connection, data: &Buffers| {
            data.query(
                Some(db),
                id,
                Window {
                    step,
                    start: 0,
                    end: now + 1,
                    limit: 1,
                },
            )
            .unwrap()
        };
        let points = read(60, &db, &data);
        assert_eq!(points[0].mean["cpu_percent"], Some(30.));
        assert_eq!(points[0].mean["ram_used_bytes"], Some(100.));
        assert_eq!(points[0].mean["rx_bps"], None);
        db.execute_batch("PRAGMA query_only=ON").unwrap();
        assert!(flush(&mut db, &mut data.pending, config, now).is_err());
        assert_eq!(data.pending.len(), 2);
        db.execute_batch("PRAGMA query_only=OFF").unwrap();
        flush(&mut db, &mut data.pending, config, now + 3600001).unwrap();
        assert!(read(60, &db, &data).is_empty());
        assert_eq!(read(300, &db, &data)[0].samples, 2);
        flush(&mut db, &mut data.pending, config, now + 7200001).unwrap();
        assert!(read(300, &db, &data).is_empty());
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn bounds() {
        let mut data = Buffers::default();
        let id = Uuid::new_v4();
        for i in 0..200 {
            data.push(id, i, [None; N], config());
        }
        assert_eq!(data.recent[&id].len(), 120);
        assert!(
            Range {
                limit: Some(361),
                ..Range::default()
            }
            .window(config(), 1234)
            .is_none()
        );
        assert!(
            Range {
                step: Some(1),
                ..Range::default()
            }
            .window(config(), 1234)
            .is_none()
        );
    }

    #[test]
    fn full_database_keeps_bounded_batch_for_retry() {
        let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let mut db = open(&path).unwrap();
        let page_count: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
        db.pragma_update(None, "max_page_count", page_count)
            .unwrap();
        let mut data = Buffers::default();
        let id = Uuid::new_v4();
        for i in 0..90 {
            data.push(id, i * 60_000, [Some(1.0); N], config());
        }
        let error = flush(&mut db, &mut data.pending, config(), 5_400_000).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code()),
            Some(rusqlite::ErrorCode::DiskFull)
        );
        assert_eq!(data.pending.len(), 108);
        assert_eq!(
            db.query_row("SELECT count(*) FROM aggregates", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        db.pragma_update(None, "max_page_count", 1000).unwrap();
        flush(&mut db, &mut data.pending, config(), 5_400_000).unwrap();
        assert!(data.pending.is_empty());
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn pending_and_response_bounds() {
        let id = Uuid::new_v4();
        let mut data = Buffers::default();
        for i in 0..5000 {
            data.push(id, i * 60_000, [Some(0.0); N], config());
        }
        assert_eq!(data.pending.len(), 4096);
        let window = Range {
            from_ms: Some(0),
            ..Range::default()
        };
        assert!(window.window(config(), 32 * 86400000).is_none());
        let recent = Window {
            step: 0,
            start: 0,
            end: 300_000_000,
            limit: 3,
        };
        let rows = data.query(None, id, recent).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows[0].at_ms < rows[2].at_ms);
        assert_eq!(rows[2].at_ms, 4999 * 60_000);
    }
}
