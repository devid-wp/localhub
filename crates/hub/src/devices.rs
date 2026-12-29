//! Durable inventory metadata. The Phase 7 credential file remains the authority for
//! enrollment, including when an owner rolls back to a previous hub binary.
use crate::{Database, Store};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use localhub_core::{Error, Snapshot, boottime, now_ms};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

pub const ACTIVE_LIMIT: usize = 256;
const RETIRED_LIMIT: usize = 256;
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Capability {
    Cpu,
    Memory,
    Storage,
    Network,
    Graphics,
    Temperature,
    Battery,
    Processes,
}

pub type Records = BTreeMap<Uuid, Record>;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Local = 0,
    Paired = 1,
    Revoked = 2,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub kind: Kind,
    pub name: Option<String>,
    hostname: Option<String>,
    pub last_seen_ms: Option<u64>,
    pub sampled_at_ms: Option<u64>,
    #[serde(default)]
    collector_issues: Vec<(String, localhub_core::collector_health::Failure)>,
    capabilities: Vec<Capability>,
    updated_ms: u64,
}

impl Record {
    pub fn new(kind: Kind, updated_ms: u64) -> Self {
        Self {
            kind,
            name: None,
            hostname: None,
            last_seen_ms: None,
            sampled_at_ms: None,
            collector_issues: Vec::new(),
            capabilities: Vec::new(),
            updated_ms,
        }
    }

    pub fn observe(
        &mut self,
        s: &Snapshot,
        at: u64,
        issues: Vec<(String, localhub_core::collector_health::Failure)>,
    ) -> bool {
        self.collector_issues = issues;
        self.hostname.clone_from(&s.hostname);
        self.last_seen_ms = Some(at);
        self.sampled_at_ms = Some(s.sampled_at_ms);
        self.updated_ms = at;
        let a = s.advanced.as_ref();
        let measured = [
            (
                Capability::Cpu,
                s.cpu_percent.is_some() || a.and_then(|a| a.cores.as_ref()).is_some(),
            ),
            (Capability::Memory, s.ram.is_some()),
            (
                Capability::Storage,
                s.root_disk.is_some() || a.and_then(|a| a.mounts.as_ref()).is_some(),
            ),
            (
                Capability::Network,
                a.and_then(|a| a.interfaces.as_ref())
                    .is_some_and(|v| !v.is_empty()),
            ),
            (
                Capability::Graphics,
                s.nvidia.as_ref().is_some_and(|v| !v.is_empty())
                    || a.and_then(|a| a.graphics.as_ref())
                        .is_some_and(|v| !v.is_empty()),
            ),
            (
                Capability::Temperature,
                a.and_then(|a| a.temperatures.as_ref())
                    .is_some_and(|v| !v.is_empty()),
            ),
            (
                Capability::Battery,
                a.and_then(|a| a.batteries.as_ref())
                    .is_some_and(|v| !v.is_empty()),
            ),
            (
                Capability::Processes,
                a.and_then(|a| a.processes.as_ref()).is_some(),
            ),
        ]
        .into_iter()
        .filter_map(|(label, available)| available.then_some(label));
        if self.capabilities.iter().copied().eq(measured.clone()) {
            false
        } else {
            self.capabilities.clear();
            self.capabilities.extend(measured);
            true
        }
    }

    pub fn retire(&mut self) {
        self.kind = Kind::Revoked;
        self.updated_ms = now_ms();
    }
}

impl Database {
    pub fn lifecycle(&self, id: Uuid, now: Duration) -> &'static str {
        if self
            .records
            .get(&id)
            .is_some_and(|r| r.kind == Kind::Revoked)
        {
            return "revoked";
        }
        let Some(entry) = self.entries.get(&id) else {
            return "disconnected";
        };
        let age = now.saturating_sub(entry.received);
        if age < entry.timeout {
            "healthy"
        } else if age < entry.timeout + Duration::from_secs(60) {
            "stale"
        } else {
            "disconnected"
        }
    }

    pub fn inventory_item(&self, id: Uuid, now: Duration) -> Option<serde_json::Value> {
        let record = self.records.get(&id)?;
        let mut item = serde_json::to_value(record).ok()?;
        item["device_id"] = serde_json::json!(id);
        item["state"] = self.lifecycle(id, now).into();
        item["authorized"] =
            (record.kind == Kind::Paired && self.registry.tokens.contains_key(&id)).into();
        item["sensor_sample_stale"] =
            (record.last_seen_ms.is_some() && self.lifecycle(id, now) != "healthy").into();
        item["clock_skew_suspected"] = serde_json::json!(
            record
                .sampled_at_ms
                .zip(record.last_seen_ms)
                .map(|(sample, seen)| sample.abs_diff(seen) > 5000)
        );
        item["clock_delta_ms"] = serde_json::json!(
            record
                .sampled_at_ms
                .zip(record.last_seen_ms)
                .map(|(sample, seen)| sample as i64 - seen as i64)
        );
        item["clipboard"] = self
            .clip_granted(localhub_core::clipboard::Peer {
                kind: localhub_core::clipboard::Kind::Agent,
                id,
            })
            .into();
        Some(item)
    }

    pub fn public_inventory_item(&self, id: Uuid, now: Duration) -> serde_json::Value {
        let record = self.records.get(&id);
        serde_json::json!({
            "device_id": id,
            "state": self.lifecycle(id, now),
            "name": record.and_then(|r| r.name.as_deref()),
            "hostname": record.and_then(|r| r.hostname.as_deref()),
            "last_seen_ms": record.and_then(|r| r.last_seen_ms),
            "capabilities": record.map(|r| r.capabilities.as_slice()).unwrap_or_default()
        })
    }

    pub fn update_record(&mut self, id: Uuid, record: Record) {
        let kind = record.kind;
        let new_local = kind == Kind::Local && !self.records.contains_key(&id);
        self.history.queue_device(id, record.clone());
        self.records.insert(id, record);
        if kind == Kind::Revoked {
            trim(&mut self.records, Kind::Revoked, RETIRED_LIMIT);
        }
        if new_local {
            trim(&mut self.records, Kind::Local, ACTIVE_LIMIT);
        }
    }
}

fn trim(records: &mut Records, kind: Kind, limit: usize) {
    let mut rows: Vec<_> = records
        .iter()
        .filter(|(_, row)| row.kind == kind)
        .map(|(&id, row)| (row.updated_ms, id))
        .collect();
    if rows.len() > limit {
        rows.sort_unstable();
        for (_, id) in rows.into_iter().rev().skip(limit) {
            records.remove(&id);
        }
    }
}

pub fn reconcile(records: &mut Records, authorized: impl Iterator<Item = Uuid>) {
    let ids: std::collections::BTreeSet<_> = authorized.collect();
    for (id, record) in records.iter_mut() {
        if record.kind == Kind::Paired && !ids.contains(id) {
            record.retire();
        }
    }
    for id in &ids {
        records
            .entry(*id)
            .or_insert_with(|| Record::new(Kind::Paired, now_ms()))
            .kind = Kind::Paired;
    }
    trim(records, Kind::Revoked, RETIRED_LIMIT);
    trim(records, Kind::Local, ACTIVE_LIMIT);
}

pub fn migrate(db: &Connection) -> Result<(), Error> {
    let schema: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if schema > 1 {
        return Err("history database schema is newer than this hub".into());
    }
    if schema == 0 {
        db.execute_batch(
            "BEGIN;
            CREATE TABLE IF NOT EXISTS device_registry(
                id TEXT PRIMARY KEY NOT NULL,
                kind INTEGER NOT NULL,
                updated INTEGER NOT NULL,
                metadata TEXT NOT NULL
            ) WITHOUT ROWID;
            PRAGMA user_version=1;
            COMMIT;",
        )?;
    }
    Ok(())
}

pub fn load(db: &Connection) -> Result<Records, Error> {
    // Only known telemetry flags are deserialized, including when reading an older database.
    let mut query =
        db.prepare("SELECT id, metadata FROM device_registry ORDER BY updated DESC LIMIT 768")?;
    let mut rows = query.query([])?;
    let mut records = Records::new();
    while let Some(row) = rows.next()? {
        let id: Uuid = row.get::<_, String>(0)?.parse()?;
        let text: String = row.get(1)?;
        records.insert(id, serde_json::from_str(&text)?);
    }
    Ok(records)
}

pub fn write(db: &Connection, id: Uuid, record: &Record) -> Result<(), Error> {
    db.prepare_cached("INSERT INTO device_registry VALUES (?1,?2,?3,?4)
        ON CONFLICT(id) DO UPDATE SET kind=excluded.kind, updated=excluded.updated, metadata=excluded.metadata")?
        .execute(params![id.to_string(), record.kind as u8, record.updated_ms as i64, serde_json::to_string(record)?])?;
    Ok(())
}

pub fn write_sample(db: &Connection, id: Uuid, record: &Record) -> Result<(), Error> {
    // The disk may have reappeared after a degraded startup. Preserve owner names
    // and prior observations if this process never loaded them.
    if record.name.is_none() || record.last_seen_ms.is_none() {
        let json: Option<String> = db
            .prepare_cached("SELECT metadata FROM device_registry WHERE id=?")?
            .query_row([id.to_string()], |row| row.get(0))
            .optional()?;
        if let Some(json) = json {
            let old: Record = serde_json::from_str(&json)?;
            let mut merged = record.clone();
            merged.name = merged.name.or(old.name);
            if merged.last_seen_ms.is_none() {
                merged.last_seen_ms = old.last_seen_ms;
                merged.sampled_at_ms = old.sampled_at_ms;
                merged.hostname = old.hostname;
                merged.capabilities = old.capabilities;
                merged.collector_issues = old.collector_issues;
            }
            return write(db, id, &merged);
        }
    }
    write(db, id, record)
}

pub fn prune(db: &Connection) -> Result<(), Error> {
    for (kind, cap) in [(Kind::Local, ACTIVE_LIMIT), (Kind::Revoked, RETIRED_LIMIT)] {
        db.execute("DELETE FROM device_registry WHERE id IN
            (SELECT id FROM device_registry WHERE kind=? ORDER BY updated DESC, id DESC LIMIT -1 OFFSET ?)",
            params![kind as u8, cap as i64])?;
    }
    Ok(())
}

pub async fn list(State(db): State<Store>) -> Json<Vec<serde_json::Value>> {
    let db = db.read().await;
    let now = boottime();
    Json(
        db.records
            .keys()
            .filter_map(|id| db.inventory_item(*id, now))
            .collect(),
    )
}

pub async fn inspect(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    db.read()
        .await
        .inventory_item(id, boottime())
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Name {
    name: String,
}

pub async fn rename(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
    Json(Name { name }): Json<Name>,
) -> Result<StatusCode, StatusCode> {
    let name = name.trim();
    if name.is_empty() || name.len() > 80 || name.contains(char::is_control) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut db = db.write().await;
    let mut record = db.records.get(&id).cloned().ok_or(StatusCode::NOT_FOUND)?;
    record.name = Some(name.to_owned());
    db.history.edit_device(id, Some(record.clone())).await?;
    db.records.insert(id, record);
    db.events.publish(crate::events::Change::Device(id));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn forget(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, StatusCode> {
    let mut db = db.write().await;
    if !db.records.contains_key(&id) {
        return Err(StatusCode::NOT_FOUND);
    }
    if db.registry.tokens.contains_key(&id) || db.lifecycle(id, boottime()) == "healthy" {
        return Err(StatusCode::CONFLICT);
    }
    db.history.edit_device(id, None).await?;
    db.records.remove(&id);
    db.entries.remove(&id);
    db.events.publish(crate::events::Change::OwnerRegistry(id));
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_phase7_and_preserve_history_and_metadata() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE aggregates(data TEXT); INSERT INTO aggregates VALUES('prior history');",
        )
        .unwrap();
        migrate(&db).unwrap();
        migrate(&db).unwrap();
        let id = Uuid::new_v4();
        let mut row = Record::new(Kind::Paired, 1);
        row.name = Some("Lab laptop".into());
        row.last_seen_ms = Some(1);
        write(&db, id, &row).unwrap();
        let no_observation = Record::new(Kind::Paired, 2);
        write_sample(&db, id, &no_observation).unwrap();
        let mut rows = load(&db).unwrap();
        assert_eq!(rows[&id].name.as_deref(), Some("Lab laptop"));
        assert_eq!(rows[&id].last_seen_ms, Some(1));
        reconcile(&mut rows, std::iter::empty());
        assert!(rows[&id].kind == Kind::Revoked);
        reconcile(&mut rows, [id].into_iter());
        assert!(rows[&id].kind == Kind::Paired);
        db.execute("DELETE FROM device_registry WHERE id=?", [id.to_string()])
            .unwrap();
        let history: String = db
            .query_row("SELECT data FROM aggregates", [], |r| r.get(0))
            .unwrap();
        assert_eq!(history, "prior history");
    }
}
