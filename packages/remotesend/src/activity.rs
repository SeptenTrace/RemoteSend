use crate::transfer::{Progress, Receipt};
use anyhow::{Result, ensure};
use iroh::{EndpointId, endpoint::Connection};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

pub fn route(conn: &Connection) -> &'static str {
    match conn.paths().iter().find(|path| path.is_selected()) {
        Some(path) if path.is_ip() => "direct",
        Some(path) if path.remote_addr().is_relay() => "relay",
        _ => "unknown",
    }
}

#[derive(Default)]
pub struct Activity {
    active: HashMap<(EndpointId, &'static str), (Value, CancellationToken)>,
    recent: VecDeque<Value>,
}

impl Activity {
    pub fn list(&self) -> Vec<&Value> {
        self.active
            .values()
            .map(|(v, _)| v)
            .chain(&self.recent)
            .collect()
    }
    pub fn receiving(&self, id: EndpointId) -> bool {
        self.active.contains_key(&(id, "receive"))
    }
    pub fn cancel(&self, id: EndpointId) {
        for ((peer, _), (_, token)) in &self.active {
            if id == *peer {
                token.cancel();
            }
        }
    }
}

/// Drop releases the per-peer slot even when the outer task is cancelled.
pub struct Job {
    key: (EndpointId, &'static str),
    activity: Arc<Mutex<Activity>>,
    pub stop: CancellationToken,
    finished: bool,
}

impl Job {
    pub fn begin(
        activity: &Arc<Mutex<Activity>>,
        peer: EndpointId,
        direction: &'static str,
        stop: CancellationToken,
    ) -> Result<Self> {
        let key = (peer, direction);
        let mut guard = activity.lock().unwrap();
        ensure!(
            !guard.active.contains_key(&key),
            "transfer already in progress"
        );
        guard.active.insert(
            key,
            (
                json!({"peer":peer.to_string(),"direction":direction,"name":"",
            "done":0,"total":0,"bytes_per_second":0,"route":"unknown","state":"active"}),
                stop.clone(),
            ),
        );
        Ok(Self {
            key,
            activity: activity.clone(),
            stop,
            finished: false,
        })
    }

    pub fn progress(&self, conn: &Connection) -> Progress {
        let (activity, key, conn) = (self.activity.clone(), self.key, conn.clone());
        let previous = Mutex::new((Instant::now(), 0u64));
        Arc::new(move |name, done, total| {
            let mut guard = activity.lock().unwrap();
            let Some((row, _)) = guard.active.get_mut(&key) else {
                return;
            };
            let mut sample = previous.lock().unwrap();
            let dt = sample.0.elapsed().as_secs_f64();
            if done == 0 || row["name"] != name || done < sample.1 || dt < 0.02 {
                row["bytes_per_second"] = json!(0);
                *sample = (Instant::now(), done);
            } else if dt >= 0.35 || done == total {
                row["bytes_per_second"] = json!(((done - sample.1) as f64 / dt) as u64);
                *sample = (Instant::now(), done);
            }
            row["name"] = json!(name);
            row["done"] = json!(done);
            row["total"] = json!(total);
            row["route"] = json!(route(&conn));
        })
    }

    pub fn finish(mut self, outcome: &Result<Vec<Receipt>>, conn: Option<&Connection>) {
        let mut guard = self.activity.lock().unwrap();
        self.finished = true;
        if let Some((mut row, _)) = guard.active.remove(&self.key) {
            if let Some(conn) = conn {
                row["route"] = json!(route(conn));
            }
            match outcome {
                Ok(files) => {
                    row["state"] = json!("complete");
                    for file in files {
                        row["name"] = json!(file.name);
                        row["done"] = json!(file.size);
                        row["total"] = json!(file.size);
                        guard.recent.push_front(row.clone());
                    }
                }
                Err(error) => {
                    row["state"] = json!("failed");
                    row["error"] = json!(error.to_string());
                    guard.recent.push_front(row);
                }
            }
            guard.recent.truncate(32);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.finished {
            self.activity.lock().unwrap().active.remove(&self.key);
        }
    }
}
