//! witness service. As a witness: admit wards, countersign chains that
//! extend what was witnessed, and record forks. As a ward: submit this
//! core's new links to a pinned peer and keep its countersignatures.
//! Only signed links cross; bodies, salts and contents never do.
use super::*;
use crate::epitaph;
use crate::keys::PublicKey;
use crate::link::{CoreLink, SignedLink};
use serde::Serialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Accept {
    name: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    seq: i64,
    #[serde(default)]
    hash: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfferedLink {
    seq: i64,
    link: String,
    sig: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    from: Head,
    links: Vec<OfferedLink>,
}

impl Core {
    // ------------------------------------------------------------ witness side

    pub(super) fn witness_accept(&self, p: Value) -> Result<Value, RpcErr> {
        let Accept { name, key } = requests::decode_raw(p)?;
        super::familiars::valid_name(&name)?;
        let key = PublicKey::parse(&key).map_err(RpcErr::invalid)?;
        self.db.tx(|tx| {
            let principal_conflict: i64 = tx.query_row(
                "SELECT COUNT(*) FROM principals WHERE key_id=?1",
                params![key.id()],
                |r| r.get(0),
            )?;
            if principal_conflict > 0 {
                return Err(RpcErr::conflict("that key is already registered to a principal here; one key cannot be both a principal and a ward"));
            }
            let n = tx.execute(
                "INSERT OR IGNORE INTO wards (name, key, key_id, created) VALUES (?1, ?2, ?3, ?4)",
                params![name, key.text(), key.id(), now_ms()],
            )?;
            if n == 0 {
                return Err(RpcErr::conflict(format!("a ward named `{name}` or with this key already exists")));
            }
            self.audit_mutation(tx, "witness.accept", &name, json!({"key_id":key.id()}))?;
            Ok(())
        })?;
        Ok(json!({"name": name, "id": key.id()}))
    }

    pub(super) fn witness_list(&self) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        if matches!(
            who,
            principal::PrincipalId::Agent
                | principal::PrincipalId::Familiar(_)
                | principal::PrincipalId::Pact(_)
        ) || !self.can_see_all(&who)
        {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "witness_list requires owner or audit visibility",
            ));
        }
        let db = self.db.lock().unwrap();
        let mut q = db.prepare(
            "SELECT w.name, w.key_id, h.seq, h.hash, h.time, (SELECT COUNT(*) FROM forks f WHERE f.ward_key = w.key_id)
             FROM wards w LEFT JOIN witnessed h ON h.ward = w.name ORDER BY w.name",
        )?;
        let rows = q.query_map([], |r| {
            Ok(json!({"name": r.get::<_, String>(0)?, "id": r.get::<_, String>(1)?, "seq": r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                      "hash": r.get::<_, Option<String>>(3)?, "time": r.get::<_, Option<i64>>(4)?, "forks": r.get::<_, i64>(5)?}))
        })?;
        Ok(Value::Array(rows.collect::<Result<Vec<_>, _>>()?))
    }

    pub(super) fn witness_drop(&self, p: Value) -> Result<Value, RpcErr> {
        let requests::Named { name } = requests::decode_raw(p)?;
        self.db.tx(|tx| {
            let key_id: String = tx
                .query_row(
                    "DELETE FROM wards WHERE name=?1 RETURNING key_id",
                    params![name],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| RpcErr::not_found(format!("no ward `{name}`")))?;
            // Forget its witnessed head; its forks stay as evidence, under its key.
            tx.execute("DELETE FROM witnessed WHERE ward=?1", params![name])?;
            self.audit_mutation(tx, "witness.drop", &name, json!({"key_id":key_id}))?;
            Ok(())
        })?;
        Ok(json!({"name": name, "dropped": true}))
    }

    /// An active ward by key id: its name and key.
    pub(crate) fn ward_by_key(&self, key_id: &str) -> Option<(String, PublicKey)> {
        let (name, key): (String, String) = self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT name, key FROM wards WHERE key_id=?1", params![key_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten()?;
        Some((name, PublicKey::parse(&key).ok()?))
    }

    /// What a ward may ask: its witnessed head, and to extend it.
    pub(crate) fn dispatch_ward(&self, name: &str, key: &PublicKey, method: &str, params: Value) -> Result<Value, RpcErr> {
        #[cfg(test)]
        super::principal::record_ward_principal(super::principal::current_principal());
        match method {
            "witness_head" => {
                let held: Option<(i64, String)> = self
                    .db
                    .lock()
                    .unwrap()
                    .query_row("SELECT seq, hash FROM witnessed WHERE ward=?1", params![name], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                Ok(match held {
                    Some((seq, hash)) => json!({"seq": seq, "hash": hash}),
                    None => json!({"seq": 0}),
                })
            }
            "witness_submit" => self.witness_submit(name, key, requests::decode_raw(params)?),
            other => Err(RpcErr::new("not_authorized", 4, format!("a ward may only submit to its witness, not call `{other}`"))),
        }
    }

    fn witness_submit(&self, ward: &str, key: &PublicKey, s: Submit) -> Result<Value, RpcErr> {
        const MAX_WITNESS_SUBMIT_LINKS: usize = 1024;
        const MAX_WITNESS_LINK_BYTES: usize = 64 * 1024;
        const MAX_WITNESS_TOTAL_BYTES: usize = 1024 * 1024;
        const MAX_FORKS_PER_WARD: i64 = 64;

        if s.links.len() > MAX_WITNESS_SUBMIT_LINKS {
            return Err(RpcErr::invalid(format!(
                "too many offered links ({} > max {MAX_WITNESS_SUBMIT_LINKS})",
                s.links.len()
            )));
        }
        let mut total_bytes: usize = 0;
        for l in &s.links {
            if l.seq < 1 {
                return Err(RpcErr::invalid(format!(
                    "epitaph seq must be >= 1, got {}",
                    l.seq
                )));
            }
            let link_bytes = l.link.len().saturating_add(l.sig.len());
            if link_bytes > MAX_WITNESS_LINK_BYTES {
                return Err(RpcErr::invalid(format!(
                    "offered link exceeds maximum size ({link_bytes} > {MAX_WITNESS_LINK_BYTES} bytes)"
                )));
            }
            total_bytes = total_bytes.saturating_add(link_bytes);
            if total_bytes > MAX_WITNESS_TOTAL_BYTES {
                return Err(RpcErr::invalid(format!(
                    "offered links exceed maximum total size ({MAX_WITNESS_TOTAL_BYTES} bytes)"
                )));
            }
        }
        if s.from.seq < 0 {
            return Err(RpcErr::invalid(format!(
                "starting seq must be >= 0, got {}",
                s.from.seq
            )));
        }

        let db = self.db.lock().unwrap();
        let held: Option<(i64, String, i64, String)> = db
            .query_row("SELECT seq, hash, time, sig FROM witnessed WHERE ward=?1", params![ward], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .optional()?;
        let (held_seq, held_hash) = held.as_ref().map(|h| (h.0, h.1.clone())).unwrap_or((0, String::new()));
        // A fork keeps the ward's own signed links, so it proves itself.
        let fork = |why: &str| -> RpcErr {
            let offered = json!(s
                .links
                .iter()
                .map(|l| json!({"seq": l.seq, "link": l.link, "sig": l.sig}))
                .collect::<Vec<_>>())
            .to_string();
            let dup: Option<i64> = db
                .query_row(
                    "SELECT 1 FROM forks WHERE ward=?1 AND held_seq=?2 AND held_hash=?3 AND offered_from_seq=?4 AND offered_from_hash=?5 AND offered=?6 LIMIT 1",
                    params![ward, held_seq, held_hash, s.from.seq, s.from.hash, offered],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten();
            if dup.is_none() {
                let existing: i64 = db
                    .query_row("SELECT COUNT(*) FROM forks WHERE ward=?1", params![ward], |r| r.get(0))
                    .unwrap_or(MAX_FORKS_PER_WARD);
                if existing < MAX_FORKS_PER_WARD {
                    let _ = db.execute(
                        "INSERT INTO forks (ward, ward_key, held_seq, held_hash, offered_from_seq, offered_from_hash, offered, time) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![ward, key.id(), held_seq, held_hash, s.from.seq, s.from.hash, offered, now_ms()],
                    );
                }
            }
            eprintln!("witness: ward `{ward}` offered a history that does not extend what was witnessed: {why}");
            RpcErr::conflict(format!("offered history does not extend the witnessed head (#{held_seq}): {why}"))
        };
        let stored = |h: &(i64, String, i64, String)| json!({"seq": h.0, "hash": h.1, "time": h.2, "sig": h.3});
        // First verify every offered link's signature under the ward key.
        // Unsigned or malformed links are not evidence of equivocation and
        // must never be recorded as forks.
        let mut parsed_links = Vec::with_capacity(s.links.len());
        for l in &s.links {
            let link = epitaph::check_link(&l.link, &l.sig, key).map_err(RpcErr::invalid)?;
            let link_seq = link["seq"].as_i64().unwrap_or(-1);
            if link_seq < 1 {
                return Err(RpcErr::invalid(format!(
                    "signed epitaph seq must be >= 1, got {link_seq}"
                )));
            }
            parsed_links.push((l, link));
        }
        if held.is_none() {
            // First visit: the witness vouches from the head it is first shown.
            if s.links.len() != 1 {
                return Err(RpcErr::invalid("a first visit sends only the current head"));
            }
        } else if s.from.seq > held_seq || (s.from.seq == held_seq && s.from.hash != held_hash) {
            if parsed_links.is_empty() {
                return Err(RpcErr::invalid("the stated starting point is not part of the witnessed history"));
            }
            return Err(fork("the stated starting point is not part of the witnessed history"));
        }
        // Check the offered links in order from the stated starting point.
        let (mut prev_seq, mut prev_hash) = match &held {
            None => {
                let first_prev = s.links[0]
                    .seq
                    .checked_sub(1)
                    .ok_or_else(|| RpcErr::invalid("epitaph seq underflow"))?;
                (first_prev, None)
            }
            Some(_) => (s.from.seq, Some(s.from.hash.clone())),
        };
        let mut passed_held = held.is_none() || s.from.seq == held_seq;
        for (l, link) in parsed_links {
            let seq = link["seq"].as_i64().unwrap_or(-1);
            let Some(expected_seq) = prev_seq.checked_add(1) else {
                return Err(RpcErr::invalid("epitaph sequence overflow"));
            };
            if seq != expected_seq || seq != l.seq {
                return Err(RpcErr::invalid(format!("epitaph {expected_seq} is missing or out of order")));
            }
            if let Some(h) = &prev_hash {
                if link["prev"].as_str() != Some(h.as_str()) {
                    return Err(fork(&format!("epitaph {seq} does not follow the previous one")));
                }
            }
            prev_seq = seq;
            prev_hash = Some(epitaph::hash(&l.link));
            // A late submitter starting before the held head must pass through it exactly.
            if seq == held_seq {
                if prev_hash.as_deref() != Some(held_hash.as_str()) {
                    return Err(fork(&format!("epitaph {seq} differs from the one witnessed")));
                }
                passed_held = true;
            }
        }
        if !passed_held {
            return Err(RpcErr::invalid("the offered links stop before the witnessed head"));
        }
        // Nothing beyond what is already witnessed: repeat its countersignature.
        if let Some(h) = &held {
            if prev_seq <= h.0 {
                return Ok(stored(h));
            }
        }
        let hash = prev_hash.ok_or_else(|| RpcErr::invalid("nothing to witness"))?;
        let time = now_ms();
        let sig = epitaph::countersign(&self.key, &key.id(), prev_seq, &hash, time);
        db.execute(
            "INSERT OR REPLACE INTO witnessed (ward, seq, hash, time, sig) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ward, prev_seq, hash, time, sig],
        )?;
        Ok(json!({"seq": prev_seq, "hash": hash, "time": time, "sig": sig}))
    }

    // --------------------------------------------------------------- ward side

    /// Submit this core's new links to pinned peer `peer` and keep its
    /// countersignature.
    pub(super) fn witness_to(&self, p: Value) -> Result<Value, RpcErr> {
        let requests::Peer { peer } = requests::decode_raw(p)?;
        let _one_at_a_time = self.witnessing.lock().unwrap();
        let (url, peer_key, mut link) = self.peer_link(&peer)?;
        let unreachable = |e: RpcErr| RpcErr::new(&e.code, e.exit, format!("witness `{peer}` ({url}): {}", e.message));
        let held = link.call("witness_head", json!({})).map_err(unreachable)?;
        let held_seq = held["seq"].as_i64().unwrap_or(0);
        let (links, from) = {
            let db = self.db.lock().unwrap();
            let local_head: i64 = db.query_row("SELECT COALESCE(MAX(seq), 0) FROM epitaphs", [], |r| r.get(0))?;
            if local_head == 0 {
                return Err(RpcErr::conflict("the chain is empty; there is nothing to witness yet"));
            }
            if held_seq > 0 {
                let ours: Option<String> = db.query_row("SELECT hash FROM epitaphs WHERE seq=?1", params![held_seq], |r| r.get(0)).optional()?;
                if ours.as_deref() != held["hash"].as_str() {
                    return Err(RpcErr::conflict(format!(
                        "witness `{peer}` holds a head this chain does not contain (#{held_seq}): this core's history differs from what it witnessed"
                    )));
                }
            }
            let first = if held_seq == 0 { local_head } else { held_seq + 1 };
            let mut q = db.prepare("SELECT seq, link, sig FROM epitaphs WHERE seq >= ?1 ORDER BY seq")?;
            let links: Vec<Value> = q
                .query_map(params![first], |r| Ok(json!({"seq": r.get::<_, i64>(0)?, "link": r.get::<_, String>(1)?, "sig": r.get::<_, String>(2)?})))?
                .filter_map(Result::ok)
                .collect();
            (links, json!({"seq": held_seq, "hash": held["hash"].as_str().unwrap_or("")}))
        };
        // The witness must countersign exactly the head offered.
        let expected = match links.last() {
            Some(l) => (l["seq"].as_i64().unwrap_or(0), epitaph::hash(l["link"].as_str().unwrap_or(""))),
            None => (held_seq, held["hash"].as_str().unwrap_or("").to_string()),
        };
        let out = link.call("witness_submit", json!({"from": from, "links": links})).map_err(unreachable)?;
        let (seq, hash, time, sig) = (out["seq"].as_i64().unwrap_or(0), out["hash"].as_str().unwrap_or(""), out["time"].as_i64().unwrap_or(0), out["sig"].as_str().unwrap_or(""));
        if (seq, hash) != (expected.0, expected.1.as_str()) {
            return Err(RpcErr::new("not_authenticated", 4, format!("witness `{peer}` countersigned #{seq}, not the head offered (#{})", expected.0)));
        }
        if !epitaph::check_countersign(&peer_key, &self.key.public().id(), seq, hash, time, sig) {
            return Err(RpcErr::new("not_authenticated", 4, format!("witness `{peer}` returned a countersignature that does not verify")));
        }
        self.db
            .lock()
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO witnessings (peer, seq, hash, time, sig) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![peer, seq, hash, time, sig],
            )?;
        Ok(json!({"peer": peer, "seq": seq, "hash": hash, "time": time}))
    }

    /// Have an RFC 3161 authority timestamp the current head link's hash.
    pub(super) fn witness_tsa(&self, p: Value) -> Result<Value, RpcErr> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Url {
            url: String,
        }
        let Url { url } = requests::decode_raw(p)?;
        let parsed = url::Url::parse(&url)
            .map_err(|e| RpcErr::invalid(format!("`{url}` is not a valid URL: {e}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(RpcErr::invalid(format!("`{url}` is not an http:// or https:// URL")));
        }
        let prog = crate::tsa::program(self.cfg.openssl.as_deref());
        if !crate::tsa::available(&prog) {
            return Err(RpcErr::new("backend_unavailable", 8, format!("openssl not found ({prog}); RFC 3161 timestamps need it")));
        }
        summonr_reagents::reagents::http_reagent::check_egress(Some(&self.cfg), &parsed).map_err(
            |e| match e {
                crate::reagent::Fail::Denied(m) => RpcErr::new("not_authorized", 4, m),
                other => RpcErr::invalid(other.message().clone()),
            },
        )?;
        let head = self.chain_head()?;
        let (seq, hash) = match (head["seq"].as_i64(), head["hash"].as_str()) {
            (Some(s), Some(h)) if s > 0 => (s, h.to_string()),
            _ => return Err(RpcErr::conflict("the chain is empty; there is nothing to timestamp yet")),
        };
        let failed = |e: String| RpcErr::new("backend_unavailable", 8, e);
        let request = crate::tsa::query(&prog, &hash).map_err(failed)?;
        let response = crate::tsa::post_with_cfg(&url, &request, Some(&self.cfg)).map_err(failed)?;
        crate::tsa::granted(&prog, &response, &hash).map_err(failed)?;
        self.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO timestamps (seq, hash, url, response, time) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![seq, hash, url, response, now_ms()],
            )?;
        Ok(json!({"url": url, "seq": seq, "hash": hash}))
    }

    /// Validate and confine a caller-supplied `tsa_ca` path: reject leading
    /// `-`, NUL, symlinks, non-regular files, and paths outside `LocalScope`.
    pub(super) fn validate_tsa_ca(
        &self,
        who: &principal::PrincipalId,
        raw_ca: &str,
        require_existing: bool,
    ) -> Result<Option<PathBuf>, RpcErr> {
        if raw_ca.is_empty() || raw_ca.starts_with('-') || raw_ca.contains('\0') {
            return Err(RpcErr::invalid(format!(
                "invalid tsa_ca path `{raw_ca}`: must be a non-empty file path not starting with `-`"
            )));
        }
        let ca_path = Path::new(raw_ca);
        self.authorize(who, &principal::Act::ReadPath { path: ca_path })?;
        match std::fs::symlink_metadata(ca_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    if let Ok(canon) = std::fs::canonicalize(ca_path) {
                        self.authorize(who, &principal::Act::ReadPath { path: &canon })?;
                    }
                    return Err(RpcErr::invalid(format!(
                        "refusing to use symlink as tsa_ca: {}",
                        ca_path.display()
                    )));
                }
                if !meta.file_type().is_file() {
                    return Err(RpcErr::invalid(format!(
                        "refusing to use non-regular file as tsa_ca: {}",
                        ca_path.display()
                    )));
                }
                let canon = std::fs::canonicalize(ca_path).map_err(|e| {
                    RpcErr::not_found(format!("cannot read tsa_ca {}: {e}", ca_path.display()))
                })?;
                self.authorize(who, &principal::Act::ReadPath { path: &canon })?;
                Ok(Some(canon))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !require_existing => Ok(None),
            Err(e) => Err(RpcErr::not_found(format!(
                "cannot read tsa_ca {}: {e}",
                ca_path.display()
            ))),
        }
    }

    /// Each stored timestamp, checked with `openssl` when a CA file is given.
    pub(super) fn timestamp_status(
        &self,
        db: &rusqlite::Connection,
        who: Option<&principal::PrincipalId>,
        ca: Option<&str>,
    ) -> Result<Vec<Value>, RpcErr> {
        /// seq, hash timestamped, authority URL, response, this chain's hash at that seq.
        type Stamp = (i64, String, String, Vec<u8>, Option<String>);
        let rows: Vec<Stamp> = {
            let mut q = db.prepare(
                "SELECT t.seq, t.hash, t.url, t.response, e.hash FROM timestamps t LEFT JOIN epitaphs e ON e.seq = t.seq ORDER BY t.seq",
            )?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, Option<String>>(4)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let prog = crate::tsa::program(self.cfg.openssl.as_deref());
        let have = !rows.is_empty() && ca.is_some() && crate::tsa::available(&prog);
        let confined_ca = match ca {
            Some(raw) => {
                let caller = match who {
                    Some(p) => p.clone(),
                    None => principal::require_principal()?,
                };
                self.validate_tsa_ca(&caller, raw, have)?
            }
            None => None,
        };
        Ok(rows.into_iter()
            .map(|(seq, hash, url, response, ours)| {
                let matches = ours.as_deref() == Some(hash.as_str());
                let verdict = match (ca, have, confined_ca.as_deref()) {
                    (None, _, _) => "unchecked (give tsa-ca FILE to check)".to_string(),
                    (Some(_), false, _) => format!("unchecked (openssl not found: {prog})"),
                    (Some(_), true, Some(ca_path)) => match crate::tsa::verify(&prog, &hash, &response, ca_path) {
                        Ok(_) => "verified".to_string(),
                        Err(e) => format!("failed: {e}"),
                    },
                    (Some(_), true, None) => "failed: missing tsa_ca file".to_string(),
                };
                json!({"seq": seq, "url": url, "verdict": verdict, "matches": matches})
            })
            .collect())
    }

    /// The latest countersignature from each witness, checked against its pinned key.
    pub(super) fn witness_status(&self, db: &rusqlite::Connection) -> Result<Vec<Value>, RpcErr> {
        let mut q = db.prepare(
            "SELECT w.peer, w.seq, w.hash, w.time, w.sig, p.key, e.hash FROM witnessings w LEFT JOIN peers p ON p.name = w.peer
             LEFT JOIN epitaphs e ON e.seq = w.seq
             WHERE w.seq = (SELECT MAX(seq) FROM witnessings x WHERE x.peer = w.peer) ORDER BY w.peer",
        )?;
        let me = self.key.public().id();
        let now = now_ms();
        let rows = q.query_map([], |r| {
            let (peer, seq, hash, time, sig, key, ours): (String, i64, String, i64, String, Option<String>, Option<String>) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?);
            // A countersignature for a head this chain no longer has is evidence of a rewrite.
            let matches = ours.as_deref() == Some(hash.as_str());
            let valid = key
                .and_then(|k| PublicKey::parse(&k).ok())
                .is_some_and(|k| epitaph::check_countersign(&k, &me, seq, &hash, time, &sig));
            Ok(json!({"peer": peer, "seq": seq, "time": time, "age_ms": now - time, "valid": valid, "matches": matches}))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn peer_link(&self, peer: &str) -> Result<(String, PublicKey, SignedLink), RpcErr> {
        let pinned: Option<(String, String)> = self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT url, key FROM peers WHERE name=?1", params![peer], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (url, peer_key) = pinned.ok_or_else(|| {
            RpcErr::not_found(format!("no pinned peer `{peer}`; add it with `summonr peer add {peer} url URL key K`"))
        })?;
        let parsed = url::Url::parse(&url)
            .map_err(|e| RpcErr::invalid(format!("peer `{peer}` URL `{url}` is not valid: {e}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(RpcErr::invalid(format!(
                "peer `{peer}` URL `{url}` must be http:// or https://"
            )));
        }
        summonr_reagents::reagents::http_reagent::check_egress(Some(&self.cfg), &parsed).map_err(
            |e| match e {
                crate::reagent::Fail::Denied(m) => RpcErr::new("not_authorized", 4, m),
                other => RpcErr::invalid(other.message().clone()),
            },
        )?;
        let peer_key = PublicKey::parse(&peer_key).map_err(RpcErr::invalid)?;
        let me = crate::keys::load(&self.paths.config.join("core.key")).map_err(RpcErr::storage)?;
        let route = crate::link::PeerRoute::new(&self.cfg, peer, &url)?;
        let link = SignedLink::new(me, peer_key, Box::new(move |f: &Value| route.send(f)));
        Ok((url, peer_key, link))
    }

    /// Compare witnessed heads across peers and against this core's local chain.
    ///
    /// Accepts optional `{"peers": ["p1", ...], "live": bool}`. When `live` is true,
    /// queries `witness_head` from each named pinned peer; otherwise compares the
    /// latest stored `witnessings` countersignatures and verifies each one.
    pub fn witness_compare(&self, params: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        if matches!(
            who,
            principal::PrincipalId::Agent
                | principal::PrincipalId::Familiar(_)
                | principal::PrincipalId::Pact(_)
        ) || !self.can_see_all(&who)
        {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "witness_compare requires owner or audit visibility",
            ));
        }

        #[derive(Deserialize, Default)]
        #[serde(deny_unknown_fields)]
        struct WitnessCompareParams {
            #[serde(default)]
            peers: Option<Vec<String>>,
            #[serde(default)]
            live: bool,
        }

        let p: WitnessCompareParams = if params.is_null() {
            WitnessCompareParams::default()
        } else {
            requests::decode_raw(params)?
        };

        let explicit_peers = p.peers.is_some();
        let peer_names: Vec<String> = match p.peers {
            Some(list) => {
                let mut seen = HashSet::new();
                list.into_iter().filter(|name| seen.insert(name.clone())).collect()
            }
            None => {
                let db = self.db.lock().unwrap();
                let mut names = BTreeSet::new();
                let mut q1 = db.prepare("SELECT name FROM peers")?;
                for row in q1.query_map([], |r| r.get::<_, String>(0))? {
                    names.insert(row?);
                }
                if !p.live {
                    let mut q2 = db.prepare("SELECT DISTINCT peer FROM witnessings")?;
                    for row in q2.query_map([], |r| r.get::<_, String>(0))? {
                        names.insert(row?);
                    }
                }
                names.into_iter().collect()
            }
        };

        let mut records = Vec::new();
        if p.live {
            for peer in peer_names {
                let (url, _, mut link) = self.peer_link(&peer)?;
                let head = link
                    .call("witness_head", json!({}))
                    .map_err(|e| RpcErr::new(&e.code, e.exit, format!("witness `{peer}` ({url}): {}", e.message)))?;
                let seq = head["seq"].as_i64().unwrap_or(0);
                if seq > 0 {
                    let hash = head["hash"].as_str().unwrap_or("").to_string();
                    let valid = !hash.is_empty();
                    records.push(WitnessRecord {
                        label: peer,
                        seq,
                        hash,
                        merkle_root: head["merkle_root"].as_str().map(str::to_string),
                        valid,
                    });
                }
            }
        } else {
            let db = self.db.lock().unwrap();
            let me = self.key.public().id();
            for peer in peer_names {
                if explicit_peers {
                    let known: i64 = db.query_row(
                        "SELECT (SELECT COUNT(*) FROM peers WHERE name=?1) + (SELECT COUNT(*) FROM witnessings WHERE peer=?1)",
                        params![peer],
                        |r| r.get(0),
                    )?;
                    if known == 0 {
                        return Err(RpcErr::not_found(format!("no pinned peer or witnessing for `{peer}`")));
                    }
                }
                let row: Option<(i64, String, i64, String, Option<String>)> = db
                    .query_row(
                        "SELECT w.seq, w.hash, w.time, w.sig, p.key
                         FROM witnessings w LEFT JOIN peers p ON p.name = w.peer
                         WHERE w.peer = ?1 ORDER BY w.seq DESC LIMIT 1",
                        params![peer],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()?;
                if let Some((seq, hash, time, sig, key)) = row {
                    let valid = key
                        .and_then(|k| PublicKey::parse(&k).ok())
                        .is_some_and(|k| epitaph::check_countersign(&k, &me, seq, &hash, time, &sig));
                    records.push(WitnessRecord {
                        label: peer,
                        seq,
                        hash,
                        merkle_root: None,
                        valid,
                    });
                }
            }
        }

        let head = self.chain_head()?;
        let head_seq = head["seq"].as_i64().unwrap_or(0);
        let head_hash = head["hash"].as_str().map(str::to_string);
        let head_merkle = head["merkle_root"].as_str().map(str::to_string);

        let peer_seqs: BTreeSet<i64> = records.iter().filter(|r| r.seq > 0).map(|r| r.seq).collect();
        {
            let db = self.db.lock().unwrap();
            for seq in &peer_seqs {
                let local_hash: Option<String> = db
                    .query_row("SELECT hash FROM epitaphs WHERE seq = ?1", params![seq], |r| r.get(0))
                    .optional()?;
                if let Some(hash) = local_hash {
                    records.push(WitnessRecord {
                        label: "local".to_string(),
                        seq: *seq,
                        hash,
                        merkle_root: if *seq == head_seq { head_merkle.clone() } else { None },
                        valid: true,
                    });
                }
            }
        }
        if head_seq > 0 && !peer_seqs.contains(&head_seq) {
            if let Some(hash) = head_hash {
                records.push(WitnessRecord {
                    label: "local".to_string(),
                    seq: head_seq,
                    hash,
                    merkle_root: head_merkle,
                    valid: true,
                });
            }
        }

        Ok(compare_witness_records_with_local(&records, Some(head_seq)))
    }
}

/// A witness or local-chain observation at a sequence number.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WitnessRecord {
    /// Peer name or `"local"` for this core's own chain.
    pub label: String,
    /// Sequence number observed.
    pub seq: i64,
    /// Link hash at `seq`.
    pub hash: String,
    /// Optional Merkle root at `seq`.
    pub merkle_root: Option<String>,
    /// Whether the observation's signature or verification succeeded.
    pub valid: bool,
}

/// Compare a set of witness and local-chain observations for split-view and
/// local-truncation conflicts.
#[cfg(test)]
pub fn compare_witness_records(records: &[WitnessRecord]) -> Value {
    compare_witness_records_with_local(records, None)
}

/// Compare witness and local-chain observations, explicitly checking whether
/// the local chain is missing or truncated behind any witnessed sequence.
pub fn compare_witness_records_with_local(records: &[WitnessRecord], local_head_seq: Option<i64>) -> Value {
    let invalid = records.iter().filter(|r| !r.valid).count();
    let has_local_at = |seq: i64| records.iter().any(|r| r.label == "local" && r.seq == seq);
    let effective_local_seq = local_head_seq.or_else(|| {
        records
            .iter()
            .filter(|r| r.label == "local")
            .map(|r| r.seq)
            .max()
    });

    let mut conflicts = Vec::new();
    let mut prefix_notes = Vec::new();

    if let Some(local_seq) = effective_local_seq {
        for r in records.iter().filter(|r| r.label != "local" && r.seq > 0) {
            if !has_local_at(r.seq) {
                let reason = if local_seq < r.seq {
                    "local_behind"
                } else {
                    "local_missing"
                };
                conflicts.push(json!({
                    "seq": r.seq,
                    "a": "local",
                    "b": r.label,
                    "local_seq": local_seq,
                    "witnessed_seq": r.seq,
                    "hash_a": Value::Null,
                    "hash_b": r.hash,
                    "reason": reason,
                }));
            }
        }
    }

    for i in 0..records.len() {
        for j in (i + 1)..records.len() {
            let a = &records[i];
            let b = &records[j];
            if a.seq == b.seq {
                if a.hash != b.hash {
                    conflicts.push(json!({
                        "seq": a.seq,
                        "a": a.label,
                        "b": b.label,
                        "hash_a": a.hash,
                        "hash_b": b.hash,
                        "reason": "split_view",
                    }));
                } else if let (Some(ma), Some(mb)) = (&a.merkle_root, &b.merkle_root) {
                    if ma != mb {
                        conflicts.push(json!({
                            "seq": a.seq,
                            "a": a.label,
                            "b": b.label,
                            "hash_a": a.hash,
                            "hash_b": b.hash,
                            "merkle_root_a": ma,
                            "merkle_root_b": mb,
                            "reason": "split_view",
                        }));
                    }
                }
            } else {
                let (low, high) = if a.seq < b.seq { (a, b) } else { (b, a) };
                if low.label == "local" && high.label != "local" && !has_local_at(high.seq) {
                    continue;
                }
                prefix_notes.push(json!({
                    "lower": low.label,
                    "lower_seq": low.seq,
                    "higher": high.label,
                    "higher_seq": high.seq,
                    "local_bridged": has_local_at(low.seq) && has_local_at(high.seq),
                }));
            }
        }
    }

    let peer_observations = records.iter().filter(|r| r.label != "local").count();
    let split_view = conflicts.iter().any(|c| c["reason"] == "split_view");
    let truncated = conflicts
        .iter()
        .any(|c| matches!(c["reason"].as_str(), Some("local_behind" | "local_missing")));
    json!({
        "ok": peer_observations > 0 && conflicts.is_empty() && invalid == 0,
        "witnesses": peer_observations,
        "split_view": split_view,
        "truncated": truncated,
        "invalid": invalid,
        "conflicts": conflicts,
        "prefix_notes": prefix_notes,
        "observations": records,
    })
}

/// Compute a deterministic SHA-256 Merkle root over an ordered slice of leaf
/// hex digests (Roadmap #6: Autonomous Cross-Realm Witness Pacts).
pub fn compute_merkle_root(leaves: &[String]) -> String {
    if leaves.is_empty() {
        return sha256_hex(b"summonr-empty-merkle-root");
    }
    let mut level: Vec<String> = leaves
        .iter()
        .map(|h| sha256_hex(format!("leaf:{h}").as_bytes()))
        .collect();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            let left = &pair[0];
            let right = pair.get(1).unwrap_or(left);
            next.push(sha256_hex(format!("node:{left}:{right}").as_bytes()));
        }
        level = next;
    }
    level.pop().unwrap()
}

/// Signed cross-realm Merkle witness pact envelope.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MerkleWitnessEnvelope {
    pub realm: String,
    pub seq: i64,
    pub merkle_root: String,
    pub signer_key: String,
    pub signature: String,
}

const MERKLE_WITNESS_DOMAIN: &[u8] = b"summonr-merkle-witness/1\0";

fn merkle_witness_signing_payload(realm: &str, seq: i64, merkle_root: &str) -> String {
    format!("{realm}|{seq}|{merkle_root}")
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("odd-length hex signature".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| "invalid hex in signature".into()))
        .collect()
}

/// Sign a cross-realm Merkle root witness envelope with the core's Ed25519 key.
pub fn sign_merkle_witness(
    key: &crate::keys::Keypair,
    realm: &str,
    seq: i64,
    merkle_root: &str,
) -> MerkleWitnessEnvelope {
    let payload = merkle_witness_signing_payload(realm, seq, merkle_root);
    let sig = hex_encode(&key.sign(MERKLE_WITNESS_DOMAIN, payload.as_bytes()));
    MerkleWitnessEnvelope {
        realm: realm.to_string(),
        seq,
        merkle_root: merkle_root.to_string(),
        signer_key: key.public().id(),
        signature: sig,
    }
}

/// Cryptographically verify a cross-realm Merkle witness envelope (no model
/// trust). Refuses forged signatures, signer mismatches, mismatched Merkle
/// roots, and replayed or downgraded sequence numbers (`seq <= last_seq`).
pub fn verify_merkle_witness(
    env: &MerkleWitnessEnvelope,
    expected_key: &PublicKey,
    expected_root: &str,
    last_witnessed_seq: i64,
) -> Result<(), String> {
    if env.seq <= last_witnessed_seq {
        return Err(format!(
            "replayed or downgraded witness sequence: offered #{}, last witnessed #{last_witnessed_seq}",
            env.seq
        ));
    }
    if env.signer_key != expected_key.id() {
        return Err(format!(
            "witness signer key mismatch: offered `{}`, expected `{}`",
            env.signer_key,
            expected_key.id()
        ));
    }
    if env.merkle_root != expected_root {
        return Err(format!(
            "witness merkle_root mismatch: offered `{}`, expected `{expected_root}`",
            env.merkle_root
        ));
    }
    let payload = merkle_witness_signing_payload(&env.realm, env.seq, &env.merkle_root);
    let sig_bytes = hex_decode(&env.signature)?;
    if !expected_key.verify(MERKLE_WITNESS_DOMAIN, payload.as_bytes(), &sig_bytes) {
        return Err("witness cryptographic signature invalid".into());
    }
    Ok(())
}
