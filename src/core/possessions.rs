//! Possession records: owner-only RPCs (`possession_start`, `possession_end`,
//! `possession_list`) tracking agent CLI processes launched as a familiar.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PossessionStart {
    familiar: String,
    os_user: String,
    argv: Vec<String>,
    #[serde(default)]
    unisolated: bool,
    pid: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PossessionEnd {
    id: String,
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    signal: Option<i32>,
}

impl Core {
    pub(super) fn possession_start(&self, p: Value) -> Result<Value, RpcErr> {
        let req: PossessionStart =
            serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))?;
        if req.familiar.trim().is_empty() {
            return Err(RpcErr::invalid("`familiar` is required"));
        }
        if req.os_user.trim().is_empty() {
            return Err(RpcErr::invalid("`os_user` is required"));
        }
        if req.argv.is_empty() {
            return Err(RpcErr::invalid("`argv` must not be empty"));
        }
        let id = new_id("po");
        let started_ms = now_ms();
        let argv_json = serde_json::to_string(&req.argv)
            .map_err(|e| RpcErr::invalid(format!("invalid argv: {e}")))?;
        let actor = audit::current_actor();
        let detail = json!({
            "familiar": req.familiar,
            "os_user": req.os_user,
            "argv": req.argv,
            "unisolated": req.unisolated,
            "pid": req.pid,
        });
        let write_res: rusqlite::Result<()> = (|| {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction()?;
            tx.execute(
                "INSERT INTO possessions (id, familiar, os_user, argv_json, unisolated, pid, started_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    id,
                    req.familiar,
                    req.os_user,
                    argv_json,
                    if req.unisolated { 1i64 } else { 0i64 },
                    req.pid,
                    started_ms,
                ],
            )?;
            audit::append_audit_tx(
                &tx,
                &self.key,
                &actor,
                "possession.start",
                &id,
                "ok",
                &detail,
            )?;
            tx.commit()?;
            Ok(())
        })();
        write_res.map_err(storage_error)?;
        Ok(json!({"id": id}))
    }

    pub(super) fn possession_end(&self, p: Value) -> Result<Value, RpcErr> {
        let req: PossessionEnd =
            serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))?;
        let ended_ms = now_ms();
        let actor = audit::current_actor();
        let detail = json!({
            "exit_code": req.exit_code,
            "signal": req.signal,
        });
        let updated: usize = (|| -> rusqlite::Result<usize> {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction()?;
            let n = tx.execute(
                "UPDATE possessions SET ended_ms=?2, exit_code=?3, signal=?4 WHERE id=?1",
                params![req.id, ended_ms, req.exit_code, req.signal],
            )?;
            if n == 1 {
                audit::append_audit_tx(
                    &tx,
                    &self.key,
                    &actor,
                    "possession.end",
                    &req.id,
                    "ok",
                    &detail,
                )?;
            }
            tx.commit()?;
            Ok(n)
        })()
        .map_err(storage_error)?;
        if updated == 0 {
            return Err(RpcErr::not_found(format!(
                "no possession `{}` found",
                req.id
            )));
        }
        Ok(json!({}))
    }

    pub(super) fn possession_list(&self, p: Value) -> Result<Value, RpcErr> {
        let _: requests::Empty = decode(p)?;
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare(
                "SELECT id, familiar, os_user, argv_json, unisolated, pid, started_ms, ended_ms, exit_code, signal
                 FROM possessions
                 ORDER BY started_ms DESC, rowid DESC
                 LIMIT 50",
            )
            .map_err(storage_error)?;
        let rows = st
            .query_map([], |r| {
                let argv_s: String = r.get(3)?;
                let argv: Value = serde_json::from_str(&argv_s).unwrap_or_else(|_| json!([]));
                let unisolated: i64 = r.get(4)?;
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "familiar": r.get::<_, String>(1)?,
                    "os_user": r.get::<_, String>(2)?,
                    "argv": argv,
                    "unisolated": unisolated != 0,
                    "pid": r.get::<_, i64>(5)?,
                    "started_ms": r.get::<_, i64>(6)?,
                    "ended_ms": r.get::<_, Option<i64>>(7)?,
                    "exit_code": r.get::<_, Option<i32>>(8)?,
                    "signal": r.get::<_, Option<i32>>(9)?,
                }))
            })
            .map_err(storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_error)?;
        Ok(Value::Array(rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::agent_socket::{OsLookup, ResolvedAgents};
    use crate::core::test_home::Home;
    use crate::util::{AgentUserConfig, AgentsConfig};

    struct FakeOs;
    impl OsLookup for FakeOs {
        fn owner_uid(&self) -> u32 {
            1000
        }
        fn group_gid(&self, name: &str) -> Option<u32> {
            (name == "summonr-agents").then_some(2000)
        }
        fn user_uid(&self, name: &str) -> Option<u32> {
            (name == "summonr-agent").then_some(1001)
        }
    }

    #[test]
    fn possession_start_end_records_and_audits() {
        let h = Home::new("");
        let started = h
            .call(
                "possession_start",
                json!({
                    "familiar": "builder",
                    "os_user": "summonr-agent",
                    "argv": ["claude", "-c"],
                    "unisolated": false,
                    "pid": 4242,
                }),
            )
            .unwrap();
        let id = started["id"].as_str().unwrap().to_string();
        assert!(id.starts_with("po-"), "{id}");

        let list1 = h.call("possession_list", json!({})).unwrap();
        let rows1 = list1.as_array().unwrap();
        assert_eq!(rows1.len(), 1);
        assert_eq!(rows1[0]["id"], id);
        assert_eq!(rows1[0]["familiar"], "builder");
        assert_eq!(rows1[0]["os_user"], "summonr-agent");
        assert_eq!(rows1[0]["argv"], json!(["claude", "-c"]));
        assert_eq!(rows1[0]["unisolated"], false);
        assert_eq!(rows1[0]["pid"], 4242);
        assert!(rows1[0]["ended_ms"].is_null());

        h.call(
            "possession_end",
            json!({"id": id, "exit_code": 3, "signal": null}),
        )
        .unwrap();

        let list2 = h.call("possession_list", json!({})).unwrap();
        let rows2 = list2.as_array().unwrap();
        assert_eq!(rows2[0]["exit_code"], 3);
        assert!(rows2[0]["ended_ms"].is_i64());

        let db = h.core.db.lock().unwrap();
        let start_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action='possession.start' AND target=?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        let end_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action='possession.end' AND target=?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((start_count, end_count), (1, 1));
    }

    #[test]
    fn possession_rpcs_refused_on_agent_socket() {
        let h = Home::new("");
        h.call("familiar_new", json!({"name": "builder"})).unwrap();
        let cfg = AgentsConfig {
            group: "summonr-agents".into(),
            users: std::collections::BTreeMap::from([(
                "summonr-agent".into(),
                AgentUserConfig {
                    familiar: "builder".into(),
                },
            )]),
            dir: None,
            possession_env: vec![],
        };
        let resolved = {
            let db = h.core.db.lock().unwrap();
            ResolvedAgents::resolve(&cfg, &h.core.paths, &db, &FakeOs).unwrap()
        };
        for method in ["possession_start", "possession_end", "possession_list"] {
            let err = h
                .core
                .handle_agent_request_as_uid(&resolved, 1001, &json!({"method": method, "params": {}}))
                .unwrap_err();
            assert_eq!(err.exit, 4, "{method}: {err:?}");
        }
    }

    #[test]
    fn possession_end_unknown_id_is_not_found() {
        let h = Home::new("");
        let err = h
            .call("possession_end", json!({"id": "po-doesnotexist", "exit_code": 0}))
            .unwrap_err();
        assert_eq!(err.exit, 3, "{err:?}");
    }
}
