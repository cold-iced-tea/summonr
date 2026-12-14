//! Host process state: the service supervisor and the table of pinned descriptors.

use super::*;

impl Supervisor {
    pub(crate) fn is_systemd(&self) -> bool {
        self.kind == "systemd"
    }

    pub(crate) fn short_unit(&self) -> &str {
        self.unit.strip_suffix(".service").unwrap_or(&self.unit)
    }

    pub(crate) fn restart_command(&self) -> String {
        if self.user_unit {
            format!("systemctl --user restart {}", self.short_unit())
        } else {
            format!("sudo systemctl restart {}", self.short_unit())
        }
    }

    pub(crate) fn stop_command(&self) -> String {
        if self.user_unit {
            format!("systemctl --user stop {}", self.short_unit())
        } else {
            format!("sudo systemctl stop {}", self.short_unit())
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        if self.is_systemd() {
            json!({
                "kind": self.kind,
                "unit": self.unit,
                "user_unit": self.user_unit,
                "restart_command": self.restart_command(),
                "stop_command": self.stop_command(),
            })
        } else {
            json!({
                "kind": self.kind,
                "unit": self.unit,
            })
        }
    }
}

impl PinTable {
    pub(crate) fn insert(&self, petition_id: &str, fds: HashMap<String, std::fs::File>) {
        if fds.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        if let Some(old) = inner.pins.remove(petition_id) {
            inner.total_fds = inner.total_fds.saturating_sub(old.len());
            inner.order.retain(|id| id != petition_id);
        }
        // Cap a single petition's FDs to MAX_PIN_FDS (drop excess cleanly; metadata pin still enforces S3).
        let mut fds = fds;
        if fds.len() > MAX_PIN_FDS {
            let mut bounded = HashMap::with_capacity(MAX_PIN_FDS);
            for (k, v) in fds.into_iter().take(MAX_PIN_FDS) {
                bounded.insert(k, v);
            }
            fds = bounded;
        }
        while inner.total_fds + fds.len() > MAX_PIN_FDS {
            let Some(oldest) = inner.order.pop_front() else {
                break;
            };
            if let Some(evicted) = inner.pins.remove(&oldest) {
                inner.total_fds = inner.total_fds.saturating_sub(evicted.len());
            }
        }
        inner.total_fds += fds.len();
        inner.pins.insert(petition_id.to_string(), fds);
        inner.order.push_back(petition_id.to_string());
    }

    pub(crate) fn verify_opath(
        &self,
        petition_id: &str,
        path: &str,
        expected: &crate::file_reagent::FileIdentity,
    ) -> Option<bool> {
        let guard = self.inner.lock().unwrap();
        let fd = guard.pins.get(petition_id)?.get(path)?;
        Some(crate::file_reagent::verify_opath_pin(fd, expected))
    }

    pub(crate) fn remove(&self, petition_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(old) = inner.pins.remove(petition_id) {
            inner.total_fds = inner.total_fds.saturating_sub(old.len());
            inner.order.retain(|id| id != petition_id);
        }
    }

    pub(crate) fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.pins.clear();
        inner.order.clear();
        inner.total_fds = 0;
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().unwrap().pins.len()
    }

    #[cfg(test)]
    pub(crate) fn fd_count(&self) -> usize {
        self.inner.lock().unwrap().total_fds
    }
}

/// Inspect the leaf cgroup segment of `/proc/self/cgroup`.
/// Returns `(leaf, is_service, user_unit)`:
/// - Only the leaf segment is checked (never ancestor slices or `user@UID.service`).
/// - `user@<uid>.service` manager cgroups are never treated as a supervised service unit.
fn parse_cgroup_leaf(cgroup: &str) -> Option<(String, bool, bool)> {
    for line in cgroup.lines() {
        let Some(path) = line.splitn(3, ':').nth(2) else {
            continue;
        };
        let trimmed = path.trim_end_matches('/');
        let Some(leaf) = trimmed.rsplit('/').next().filter(|s| !s.is_empty()) else {
            continue;
        };
        let is_user_manager = leaf.starts_with("user@") && leaf.ends_with(".service");
        let is_service = leaf.ends_with(".service") && !is_user_manager;
        let user_unit = trimmed.contains("/user@");
        return Some((leaf.to_string(), is_service, user_unit));
    }
    None
}

/// True when `ppid` is the systemd manager that directly started this service
/// unit: PID 1 for system units, or a `systemd --user` manager process for user
/// units.
fn is_unit_main_process(
    ppid: u32,
    user_unit: bool,
    parent_comm: Option<&str>,
    parent_cgroup: Option<&str>,
) -> bool {
    if !user_unit {
        ppid == 1
    } else {
        parent_comm.is_some_and(|c| c.trim() == "systemd")
            && parent_cgroup.is_some_and(|cg| cg.contains("/user@"))
    }
}

fn detect_supervisor_from(
    invocation_id: Option<&str>,
    notify_socket: Option<&str>,
    cgroup: Option<&str>,
    ppid: u32,
    parent_comm: Option<&str>,
    parent_cgroup: Option<&str>,
) -> Option<Supervisor> {
    let has_invocation = invocation_id.is_some_and(|s| !s.trim().is_empty());
    let has_notify = notify_socket.is_some_and(|s| !s.trim().is_empty());
    if !has_invocation && !has_notify {
        return None;
    }
    match cgroup.and_then(parse_cgroup_leaf) {
        Some((leaf, true, user_unit))
            if has_invocation && is_unit_main_process(ppid, user_unit, parent_comm, parent_cgroup) =>
        {
            Some(Supervisor {
                kind: "systemd".into(),
                unit: leaf,
                user_unit,
            })
        }
        Some((leaf, _, user_unit)) => Some(Supervisor {
            kind: "unknown".into(),
            unit: leaf,
            user_unit,
        }),
        None => Some(Supervisor {
            kind: "unknown".into(),
            unit: "unknown".into(),
            user_unit: false,
        }),
    }
}

pub(super) fn detect_supervisor() -> Option<Supervisor> {
    let invocation_id = std::env::var("INVOCATION_ID").ok();
    let notify_socket = std::env::var("NOTIFY_SOCKET").ok();
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok();
    let ppid = std::os::unix::process::parent_id();
    let parent_comm = std::fs::read_to_string(format!("/proc/{ppid}/comm")).ok();
    let parent_cgroup = std::fs::read_to_string(format!("/proc/{ppid}/cgroup")).ok();
    detect_supervisor_from(
        invocation_id.as_deref(),
        notify_socket.as_deref(),
        cgroup.as_deref(),
        ppid,
        parent_comm.as_deref(),
        parent_cgroup.as_deref(),
    )
}

#[cfg(test)]
mod supervisor_tests;
