use crate::path::Path;
use crate::transfer::{FileProgress, Receipt};
use anyhow::{Result, ensure};
use iroh::{EndpointId, endpoint::Connection};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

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
    completed: Mutex<VecDeque<Value>>,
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
            "done":0,"total":0,"bytes_per_second":0,"route":"unknown","path":"unknown",
            "state":"active","resumed":0,"attempt":1}),
                stop.clone(),
            ),
        );
        Ok(Self {
            key,
            activity: activity.clone(),
            stop,
            finished: false,
            completed: Mutex::default(),
        })
    }

    pub fn begin_attempt(&self, attempt: u8, reconnecting: bool) {
        let mut guard = self.activity.lock().unwrap();
        if let Some((row, _)) = guard.active.get_mut(&self.key) {
            row["attempt"] = json!(attempt);
            row["bytes_per_second"] = json!(0);
            row["state"] = json!(if reconnecting {
                "reconnecting"
            } else {
                "active"
            });
            Path::Unknown.fields(row);
        }
    }

    pub fn progress(&self, conn: &Connection) -> FileProgress {
        let (activity, key, conn) = (self.activity.clone(), self.key, conn.clone());
        let previous = Mutex::new((Instant::now(), 0u64));
        Arc::new(move |name, done, total, resumed| {
            let mut guard = activity.lock().unwrap();
            let Some((row, _)) = guard.active.get_mut(&key) else {
                return;
            };
            let mut sample = previous.lock().unwrap();
            let dt = sample.0.elapsed().as_secs_f64();
            // Hashing and verifying an existing prefix do not transfer bytes.
            // Reset at the verified offset, even if preparation took minutes.
            if resumed.is_none_or(|offset| done == offset) || row["name"] != name || done < sample.1
            {
                row["bytes_per_second"] = json!(0);
                *sample = (Instant::now(), done);
            } else if dt >= 0.35 || (done == total && dt >= 0.02) {
                row["bytes_per_second"] = json!(((done - sample.1) as f64 / dt) as u64);
                *sample = (Instant::now(), done);
            }
            row["resumed"] = json!(resumed.unwrap_or(0));
            row["name"] = json!(name);
            row["done"] = json!(done);
            row["total"] = json!(total);
            Path::selected(&conn).fields(row);
        })
    }

    /// Keep individually confirmed files even when the rest of a batch is
    /// interrupted. Publish the history only once the batch leaves active state.
    pub fn record(&self, file: &Receipt, path: Path) {
        let mut guard = self.activity.lock().unwrap();
        let Some((row, _)) = guard.active.get_mut(&self.key) else {
            return;
        };
        let mut complete = row.clone();
        path.fields(&mut complete);
        complete["state"] = json!("complete");
        complete["name"] = json!(file.name);
        complete["done"] = json!(file.size);
        complete["total"] = json!(file.size);
        complete["resumed"] = json!(file.resumed);
        complete["bytes_per_second"] = json!(0);
        let mut completed = self.completed.lock().unwrap();
        completed.push_front(complete);
        completed.truncate(32);
        // A subsequent error between offers is a batch error. Do not
        // attribute it to the last file, which is already on disk.
        row["name"] = json!("");
        for field in ["done", "total", "resumed", "bytes_per_second"] {
            row[field] = json!(0);
        }
    }

    pub fn finish(mut self, error: Option<&anyhow::Error>) {
        let mut guard = self.activity.lock().unwrap();
        self.finished = true;
        if let Some((mut row, _)) = guard.active.remove(&self.key) {
            for mut complete in self.completed.get_mut().unwrap().drain(..).rev() {
                complete["batch_complete"] = json!(error.is_none());
                guard.recent.push_front(complete);
            }
            if let Some(error) = error {
                row["state"] = json!("failed");
                row["error"] = json!(error.to_string());
                row["bytes_per_second"] = json!(0);
                guard.recent.push_front(row);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_each_receipt_path_when_a_batch_upgrades() {
        let activity = Arc::new(Mutex::new(Activity::default()));
        let job = Job::begin(
            &activity,
            iroh::SecretKey::generate().public(),
            "send",
            CancellationToken::new(),
        )
        .unwrap();
        let files = ["one.png", "two.png"].map(|name| Receipt {
            name: name.into(),
            size: 1,
            resumed: 0,
            blake3: "test".into(),
        });
        job.record(&files[0], Path::Relay);
        job.begin_attempt(2, true);
        job.begin_attempt(2, false);
        job.record(&files[1], Path::Ipv6);
        job.finish(None);
        let activity = activity.lock().unwrap();
        let rows = activity.list();
        assert_eq!(rows[0]["name"], "two.png");
        assert_eq!(rows[0]["path"], "ipv6");
        assert_eq!(rows[0]["attempt"], 2);
        assert_eq!(rows[1]["attempt"], 1);
        assert_eq!(rows[0]["batch_complete"], true);
        assert_eq!(rows[1]["name"], "one.png");
        assert_eq!(rows[1]["path"], "relay");
    }

    #[test]
    fn a_later_failure_preserves_verified_files_without_finishing_the_batch() {
        let activity = Arc::new(Mutex::new(Activity::default()));
        let job = Job::begin(
            &activity,
            iroh::SecretKey::generate().public(),
            "receive",
            CancellationToken::new(),
        )
        .unwrap();
        let file = Receipt {
            name: "complete.bin".into(),
            size: 50,
            resumed: 32,
            blake3: "test".into(),
        };
        job.record(&file, Path::Ipv4);
        job.finish(Some(&anyhow::anyhow!("disconnected")));
        let guard = activity.lock().unwrap();
        let rows = guard.list();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["state"], "failed");
        assert_ne!(rows[0]["name"], "complete.bin");
        assert_eq!(rows[1]["state"], "complete");
        assert_eq!(rows[1]["resumed"], 32);
        assert_eq!(rows[1]["batch_complete"], false);
    }
}
