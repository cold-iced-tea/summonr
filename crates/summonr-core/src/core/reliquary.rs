//! Reliquary service: publish, retract, browse, export, import, and inscribe
//! signed ritual packs across cores or offline files. Grants never travel.
use super::*;
use crate::keys::PublicKey;
use crate::reliquary::{
    self, collect_pinned_children, PackEvidence, PackManifest, PackRitual, SignedPack,
    PACK_FORMAT_V1,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishArgs {
    ritual: String,
    #[serde(default)]
    version: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetractArgs {
    name: String,
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    #[serde(default)]
    peer: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackRefArgs {
    #[serde(default)]
    peer: Option<String>,
    name: String,
    #[serde(default)]
    version: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportArgs {
    name: String,
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    file: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportArgs {
    file: String,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    peer: Option<String>,
    #[serde(default)]
    replace: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InscribePackArgs {
    #[serde(default)]
    peer: Option<String>,
    name: String,
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    replace: bool,
}

/// The most a pack's import report may weigh: well under the frame limit
/// of the socket it is sent over, with room for the rest of the reply.
const PACK_REPLY_BYTES: usize = 16 * 1024 * 1024;

impl Core {
    /// Look up a pinned peer's public key by its key ID (for signed peer reliquary reads).
    pub(super) fn peer_by_key(&self, key_id: &str) -> Option<(String, PublicKey)> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare("SELECT name, key FROM peers").ok()?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .ok()?;
        for row in rows.flatten() {
            if let Ok(pk) = PublicKey::parse(&row.1) {
                if pk.id() == key_id {
                    return Some((row.0, pk));
                }
            }
        }
        None
    }

    /// Look up a pinned peer's `(url, PublicKey)` by peer name.
    fn peer_endpoint(&self, peer: &str) -> Result<(String, PublicKey), RpcErr> {
        let db = self.db.lock().unwrap();
        Self::peer_endpoint_in(&db, peer)
    }

    fn peer_endpoint_in(db: &rusqlite::Connection, peer: &str) -> Result<(String, PublicKey), RpcErr> {
        let row: Option<(String, String)> = db
            .query_row(
                "SELECT url, key FROM peers WHERE name=?1",
                params![peer],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((url, key_text)) = row else {
            return Err(RpcErr::not_found(format!(
                "no pinned peer `{peer}`; add it with `summonr peer add {peer} url URL key K`"
            )));
        };
        let key = PublicKey::parse(&key_text)
            .map_err(|e| RpcErr::storage(format!("peer `{peer}` key: {e}")))?;
        Ok((url, key))
    }

    /// Send a signed RPC to a pinned peer core.
    fn reliquary_send(&self, peer: &str, method: &str, params: Value) -> Result<Value, RpcErr> {
        self.pact_send(peer, method, params)
    }

    /// Recursively collect the topological closure of pinned child rituals for `def`.
    fn collect_closure(
        &self,
        def: &Ritual,
        visited: &mut BTreeSet<(String, u32)>,
        out: &mut Vec<PackRitual>,
        evidence: &mut Vec<PackEvidence>,
    ) -> Result<(), RpcErr> {
        let mut refs = Vec::new();
        collect_pinned_children(&def.steps, &mut refs);
        collect_pinned_children(&def.finally, &mut refs);
        for (cname, cver, chash) in refs {
            let Some((v, h, cdef)) = self.load_ritual(&cname, cver)? else {
                return Err(RpcErr::not_found(format!(
                    "cannot package `{}`: child ritual `{cname}` is missing from the grimoire",
                    def.ritual
                )));
            };
            if let Some(expected) = chash {
                if h != expected {
                    return Err(RpcErr::conflict(format!(
                        "child ritual `{cname}` v{v} hash {h} does not match pinned {expected}"
                    )));
                }
            }
            if visited.insert((cname.clone(), v)) {
                self.collect_closure(&cdef, visited, out, evidence)?;
                if let Some(ev) = self.pack_evidence_for(&cname, v)? {
                    evidence.push(ev);
                }
                out.push(PackRitual::new(cname, v, h, cdef));
            }
        }
        Ok(())
    }

    /// Build author-claimed `PackEvidence` from a local baseline, if one exists.
    fn pack_evidence_for(&self, ritual: &str, version: u32) -> Result<Option<PackEvidence>, RpcErr> {
        let Some(b) = self.baseline(ritual, version)? else {
            return Ok(None);
        };
        Ok(Some(PackEvidence {
            ritual: ritual.into(),
            version,
            model: b["model"].as_str().map(str::to_string),
            set_name: b["set"].as_str().unwrap_or("").into(),
            set_hash: b["set_hash"].as_str().unwrap_or("").into(),
            fingerprint: b["fingerprint"].clone(),
            account: b["account"].clone(),
            created: b["created"].as_i64().unwrap_or(0),
            mode: b["mode"].as_str().unwrap_or("simulated").into(),
            touchstone: b.get("touchstone").filter(|v| !v.is_null()).cloned(),
            author_claimed: true,
        }))
    }

    /// Load a locally published pack by name and optional version.
    fn load_local_pack(&self, name: &str, version: Option<u32>) -> Result<SignedPack, RpcErr> {
        let db = self.db.lock().unwrap();
        let raw: Option<String> = match version {
            Some(v) => db
                .query_row(
                    "SELECT pack_json FROM reliquary_packs WHERE name=?1 AND version=?2",
                    params![name, v],
                    |r| r.get(0),
                )
                .optional()?,
            None => db
                .query_row(
                    "SELECT pack_json FROM reliquary_packs WHERE name=?1 ORDER BY version DESC LIMIT 1",
                    params![name],
                    |r| r.get(0),
                )
                .optional()?,
        };
        let Some(text) = raw else {
            return Err(RpcErr::not_found(format!(
                "no published pack `{name}` in this core's reliquary"
            )));
        };
        serde_json::from_str(&text)
            .map_err(|e| RpcErr::storage(format!("stored pack is damaged: {e}")))
    }

    pub(super) fn reliquary_publish(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let p: PublishArgs = requests::decode_raw(p)?;
        if !eff.scope.allows_ritual(&p.ritual) {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("ritual `{}` is outside your scope", p.ritual),
            ));
        }
        let (v, h, def) = self
            .load_ritual(&p.ritual, p.version)?
            .ok_or_else(|| self.no_ritual_err(&p.ritual, ""))?;
        // Ensure ritual validates cleanly before publishing.
        ritual::validate_ritual(&def, &self.resolver(), Some(&self.cfg), self.cfg.max_depth())
            .map_err(|e| RpcErr::invalid(e.join("; ")))?;

        let mut visited = BTreeSet::new();
        visited.insert((p.ritual.clone(), v));
        let mut children = Vec::new();
        let mut evidence = Vec::new();
        self.collect_closure(&def, &mut visited, &mut children, &mut evidence)?;
        for child in &children {
            if !eff.scope.allows_ritual(&child.name) {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!("child ritual `{}` is outside your scope", child.name),
                ));
            }
        }
        if let Some(ev) = self.pack_evidence_for(&p.ritual, v)? {
            evidence.push(ev);
        }

        let created = now_ms();
        let manifest = PackManifest {
            format: PACK_FORMAT_V1,
            name: p.ritual.clone(),
            version: v,
            description: def.description.clone(),
            author_key: self.key.public().text(),
            created,
            root: PackRitual::new(p.ritual.clone(), v, h, def),
            children,
            evidence,
            retracted: None,
        };
        let signed = reliquary::sign_pack(&self.key, manifest);
        let pack_json = serde_json::to_string(&signed).unwrap_or_default();
        self.db.tx(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO reliquary_packs (name, version, hash, author_key, pack_json, created, retracted)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
                params![
                    signed.manifest.name,
                    signed.manifest.version,
                    signed.manifest_hash,
                    signed.manifest.author_key,
                    pack_json,
                    created,
                ],
            )?;
            self.audit_mutation(
                tx,
                "reliquary.publish",
                &signed.manifest.name,
                json!({
                    "version": signed.manifest.version,
                    "hash": signed.manifest_hash,
                    "children": signed.manifest.children.len(),
                }),
            )?;
            Ok(())
        })?;
        Ok(json!({
            "pack": signed.manifest.name,
            "version": signed.manifest.version,
            "hash": signed.manifest_hash,
            "author_key": signed.manifest.author_key,
            "children": signed.manifest.children.len(),
            "evidence": signed.manifest.evidence.len(),
        }))
    }

    pub(super) fn reliquary_retract(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let p: RetractArgs = requests::decode_raw(p)?;
        if !eff.scope.allows_ritual(&p.name) {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("ritual `{}` is outside your scope", p.name),
            ));
        }
        let mut pack = self.load_local_pack(&p.name, p.version)?;
        let reason = p.reason.unwrap_or_else(|| "retracted by author".into());
        pack.manifest.retracted = Some(reason.clone());
        let signed = reliquary::sign_pack(&self.key, pack.manifest);
        let pack_json = serde_json::to_string(&signed).unwrap_or_default();
        self.db.tx(|tx| {
            tx.execute(
                "UPDATE reliquary_packs SET hash=?3, pack_json=?4, retracted=?5 WHERE name=?1 AND version=?2",
                params![
                    signed.manifest.name,
                    signed.manifest.version,
                    signed.manifest_hash,
                    pack_json,
                    reason,
                ],
            )?;
            self.audit_mutation(
                tx,
                "reliquary.retract",
                &signed.manifest.name,
                json!({
                    "version": signed.manifest.version,
                    "hash": signed.manifest_hash,
                    "reason": reason,
                }),
            )?;
            Ok(())
        })?;
        Ok(json!({
            "pack": signed.manifest.name,
            "version": signed.manifest.version,
            "hash": signed.manifest_hash,
            "retracted": reason,
        }))
    }

    pub(super) fn reliquary_add_peer(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::Peer = requests::decode_raw(p)?;
        let (url, key) = self.db.tx(|tx| {
            let (url, key) = Self::peer_endpoint_in(tx, &p.peer)?;
            tx.execute(
                "INSERT OR REPLACE INTO reliquary_peers (peer, added) VALUES (?1, ?2)",
                params![p.peer, now_ms()],
            )?;
            self.audit_mutation(tx, "reliquary.add_peer", &p.peer, json!({"url":url,"key_id":key.id()}))?;
            Ok((url, key))
        })?;
        Ok(json!({
            "peer": p.peer,
            "url": url,
            "key": key.text(),
        }))
    }

    pub(super) fn reliquary_remove_peer(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::Peer = requests::decode_raw(p)?;
        self.db.tx(|tx| {
            let n = tx.execute("DELETE FROM reliquary_peers WHERE peer=?1", params![p.peer])?;
            if n == 0 {
                return Err(RpcErr::not_found(format!(
                    "peer `{}` is not in the reliquary list",
                    p.peer
                )));
            }
            self.audit_mutation(tx, "reliquary.remove_peer", &p.peer, json!({"removed":true}))?;
            Ok(())
        })?;
        Ok(json!({"removed": p.peer}))
    }

    pub(super) fn reliquary_local_catalog(&self) -> Result<Value, RpcErr> {
        self.reliquary_local_catalog_scoped(None)
    }

    fn reliquary_local_catalog_scoped(
        &self,
        scope: Option<&summonr_authority::scope::Scope>,
    ) -> Result<Value, RpcErr> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(
            "SELECT name, version, hash, author_key, pack_json, created, retracted
             FROM reliquary_packs ORDER BY name, version DESC",
        )?;
        let rows = st.query_map([], |r| {
            let name: String = r.get(0)?;
            let version: u32 = r.get(1)?;
            let hash: String = r.get(2)?;
            let author_key: String = r.get(3)?;
            let pack_json: String = r.get(4)?;
            let created: i64 = r.get(5)?;
            let retracted: Option<String> = r.get(6)?;
            Ok((name, version, hash, author_key, pack_json, created, retracted))
        })?;
        let mut items = Vec::new();
        for row in rows {
            let (name, version, hash, author_key, pack_json, created, retracted) = row?;
            let parsed: Option<SignedPack> = serde_json::from_str(&pack_json).ok();
            if let Some(sc) = scope {
                if !sc.allows_ritual(&name) {
                    continue;
                }
                let Some(ref pack) = parsed else {
                    continue;
                };
                if !pack
                    .manifest
                    .children
                    .iter()
                    .all(|c| sc.allows_ritual(&c.name))
                {
                    continue;
                }
            }
            let (desc, children, evidence) = parsed
                .map(|p| {
                    (
                        p.manifest.description,
                        p.manifest.children.len(),
                        p.manifest.evidence.len(),
                    )
                })
                .unwrap_or_default();
            items.push(json!({
                "name": name,
                "version": version,
                "hash": hash,
                "author_key": author_key,
                "description": desc,
                "children": children,
                "evidence": evidence,
                "created": created,
                "retracted": retracted,
            }));
        }
        Ok(Value::Array(items))
    }

    pub(super) fn reliquary_list(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let p: ListArgs = requests::decode_raw(p)?;
        match p.peer {
            None => {
                let packs = self.reliquary_local_catalog_scoped(Some(&eff.scope))?;
                let db = self.db.lock().unwrap();
                let mut st = db.prepare("SELECT peer, added FROM reliquary_peers ORDER BY peer")?;
                let peers: Vec<Value> = st
                    .query_map([], |r| {
                        Ok(json!({"peer": r.get::<_, String>(0)?, "added": r.get::<_, i64>(1)?}))
                    })?
                    .collect::<Result<_, _>>()?;
                Ok(json!({"packs": packs, "peers": peers}))
            }
            Some(peer) => {
                let raw_packs = self.reliquary_send(&peer, "reliquary_catalog", json!({}))?;
                let packs = match raw_packs {
                    Value::Array(arr) => Value::Array(
                        arr.into_iter()
                            .filter(|item| {
                                item.get("name")
                                    .and_then(|v| v.as_str())
                                    .is_some_and(|n| eff.scope.allows_ritual(n))
                            })
                            .collect(),
                    ),
                    other => other,
                };
                Ok(json!({"peer": peer, "packs": packs}))
            }
        }
    }

    /// Fetch and strictly verify a pack from local store or a pinned peer.
    fn fetch_verified_pack(
        &self,
        peer: Option<&str>,
        name: &str,
        version: Option<u32>,
    ) -> Result<(SignedPack, PublicKey), RpcErr> {
        match peer {
            None => {
                let pack = self.load_local_pack(name, version)?;
                let key = self.key.public();
                reliquary::verify_pack(&pack, &key)
                    .map_err(|e| RpcErr::new("verification_failed", 15, e))?;
                Ok((pack, key))
            }
            Some(peer_name) => {
                let (_, key) = self.peer_endpoint(peer_name)?;
                let raw = self.reliquary_send(
                    peer_name,
                    "reliquary_fetch",
                    json!({"name": name, "version": version}),
                )?;
                let pack: SignedPack = serde_json::from_value(raw).map_err(|e| {
                    RpcErr::new("verification_failed", 15, format!("invalid pack payload: {e}"))
                })?;
                reliquary::verify_pack(&pack, &key)
                    .map_err(|e| RpcErr::new("verification_failed", 15, e))?;
                Ok((pack, key))
            }
        }
    }

    pub(super) fn reliquary_show(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let p: PackRefArgs = requests::decode_raw(p)?;
        if !eff.scope.allows_ritual(&p.name) {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!(
                    "principal `{who}` is not permitted to inspect reliquary pack `{}`",
                    p.name
                ),
            ));
        }
        let (pack, key) = self.fetch_verified_pack(p.peer.as_deref(), &p.name, p.version)?;
        for child in &pack.manifest.children {
            if !eff.scope.allows_ritual(&child.name) {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!(
                        "principal `{who}` is not permitted to inspect child ritual `{}` of reliquary pack `{}`",
                        child.name, pack.manifest.name
                    ),
                ));
            }
        }
        let effects = self.preview_pack_effects(&pack)?;
        Ok(json!({
            "pack": pack.manifest.name,
            "version": pack.manifest.version,
            "hash": pack.manifest_hash,
            "author_key": pack.manifest.author_key,
            "author_id": key.id(),
            "verified": true,
            "description": pack.manifest.description,
            "retracted": pack.manifest.retracted,
            "children": pack.manifest.children.iter().map(|c| json!({"name": c.name, "version": c.version, "hash": c.hash})).collect::<Vec<_>>(),
            "evidence": pack.manifest.evidence,
            "effects": effects,
            "grants_included": false,
        }))
    }

    pub(super) fn reliquary_export(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let eff = self.effective_principal(&who)?;
        let p: ExportArgs = requests::decode_raw(p)?;
        if !eff.scope.allows_ritual(&p.name) {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("ritual `{}` is outside your scope", p.name),
            ));
        }
        let pack = self.load_local_pack(&p.name, p.version)?;
        for child in &pack.manifest.children {
            if !eff.scope.allows_ritual(&child.name) {
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    format!("child ritual `{}` is outside your scope", child.name),
                ));
            }
        }
        reliquary::verify_pack(&pack, &self.key.public())
            .map_err(|e| RpcErr::new("verification_failed", 15, e))?;
        if let Some(ref file) = p.file {
            let text = serde_json::to_string_pretty(&pack).unwrap_or_default() + "\n";
            self.write_host_export(
                &who,
                storage::HostExport {
                    method: "reliquary_export",
                    path: Path::new(file),
                    tmp_prefix: ".reliquary-export",
                    replace: true,
                },
                |f| {
                    use std::io::Write as _;
                    f.write_all(text.as_bytes())
                        .map_err(|e| RpcErr::invalid(format!("cannot write {file}: {e}")))
                },
                |_| {
                    Some((
                        "reliquary.export",
                        pack.manifest.name.clone(),
                        json!({
                            "version": pack.manifest.version,
                            "hash": pack.manifest_hash,
                            "file": file,
                        }),
                    ))
                },
            )?;
            Ok(json!({
                "pack": pack.manifest.name,
                "version": pack.manifest.version,
                "hash": pack.manifest_hash,
                "file": file,
            }))
        } else {
            self.db.tx(|tx| {
                self.audit_mutation(
                    tx,
                    "reliquary.export",
                    &pack.manifest.name,
                    json!({
                        "version": pack.manifest.version,
                        "hash": pack.manifest_hash,
                        "stdout": true,
                    }),
                )?;
                Ok(())
            })?;
            Ok(json!({
                "name": pack.manifest.name,
                "version": pack.manifest.version,
                "hash": pack.manifest_hash,
                "pack": pack,
            }))
        }
    }

    pub(super) fn reliquary_import(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: ImportArgs = requests::decode_raw(p)?;
        let text = self.read_host_file(&who, std::path::Path::new(&p.file))?;
        let pack: SignedPack = serde_json::from_str(&text)
            .map_err(|e| RpcErr::invalid(format!("invalid pack file {}: {e}", p.file)))?;
        let trusted = match (p.key.as_deref(), p.peer.as_deref()) {
            (Some(k), _) => PublicKey::parse(k).map_err(RpcErr::invalid)?,
            (None, Some(peer)) => self.peer_endpoint(peer)?.1,
            (None, None) => {
                // Check if author_key matches this core or a pinned peer; never trust an unpinned key.
                let claimed = PublicKey::parse(&pack.manifest.author_key)
                    .map_err(|e| RpcErr::new("verification_failed", 15, e))?;
                if claimed == self.key.public() {
                    claimed
                } else if let Some((_, pk)) = self.peer_by_key(&claimed.id()) {
                    pk
                } else {
                    return Err(RpcErr::new(
                        "verification_failed",
                        15,
                        "pack author key is not pinned; pass `key ed25519:...` or pin the peer first",
                    ));
                }
            }
        };
        reliquary::verify_pack(&pack, &trusted)
            .map_err(|e| RpcErr::new("verification_failed", 15, e))?;
        self.save_ritual_as(
            &who,
            inscribe::SaveSource::ReliquaryImport {
                pack: &pack,
                trusted: &trusted,
                replace: p.replace,
            },
        )
    }

    pub(super) fn reliquary_inscribe(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: InscribePackArgs = requests::decode_raw(p)?;
        let (pack, key) = self.fetch_verified_pack(p.peer.as_deref(), &p.name, p.version)?;
        self.save_ritual_as(
            &who,
            inscribe::SaveSource::ReliquaryInscribe {
                pack: &pack,
                trusted: &key,
                replace: p.replace,
            },
        )
    }

    /// Compute the static effect plan of a pack's root ritual using its bundled child closure.
    fn preview_pack_effects(&self, pack: &SignedPack) -> Result<Vec<Value>, RpcErr> {
        let resolve = |name: &str, ver: Option<u32>| -> Option<ritual::Resolved> {
            pack.manifest
                .children
                .iter()
                .rev()
                .find(|c| c.name == name && ver.is_none_or(|v| c.version == v))
                .map(|c| (c.version, c.hash.clone(), c.definition.clone()))
        };
        let effects = ritual::validate_ritual(
            &pack.manifest.root.definition,
            &resolve,
            Some(&self.cfg),
            self.cfg.max_depth(),
        )
        .map_err(|e| RpcErr::invalid(e.join("; ")))?
        .effects;
        Ok(effects
            .into_iter()
            .map(|e| {
                json!({
                    "step": e.step,
                    "kind": e.kind,
                    "what": e.what,
                    "effect": e.effect,
                    "determinism": e.determinism,
                    "notes": e.notes,
                })
            })
            .collect())
    }

    /// Inscribe a verified pack's full closure into the local grimoire.
    /// Never transfers grants; records author-claimed evidence separately from local baselines.
    ///
    /// **Caller invariant:** only `Core::save_ritual_as` (and unit tests) may
    /// call this helper, after authorizing `Act::Save` for every ritual in the
    /// pack. Do not call it directly from other handlers.
    pub(super) fn inscribe_verified_pack(
        &self,
        pack: &SignedPack,
        trusted: &PublicKey,
        replace: bool,
    ) -> Result<Value, RpcErr> {
        if let Some(ref why) = pack.manifest.retracted {
            return Err(RpcErr::conflict(format!(
                "pack `{}` v{} was retracted by its author: {why}",
                pack.manifest.name, pack.manifest.version
            )));
        }
        // The reply names the pack. One too long to send back would be
        // saved with nothing said of the grants it brought back.
        if pack.manifest.name.len() > 256 {
            return Err(RpcErr::invalid("a pack's name may be at most 256 bytes"));
        }
        let effects = self.preview_pack_effects(pack)?;
        let mut inscribed = Vec::new();
        let all_rituals: Vec<&PackRitual> = pack
            .manifest
            .children
            .iter()
            .chain(std::iter::once(&pack.manifest.root))
            .collect();

        // Check for hash conflicts before writing anything.
        for pr in &all_rituals {
            if let Some((existing_v, existing_h, _)) = self.load_ritual(&pr.name, None)? {
                if existing_h != pr.hash && !replace {
                    return Err(RpcErr::conflict(format!(
                        "ritual `{}` already exists locally at v{existing_v} with a different hash; pass `replace` to save a new version",
                        pr.name
                    )));
                }
            }
        }

        fn rewrite_child_refs(
            steps: &mut [ritual::Step],
            remapped: &BTreeMap<(String, u32), (u32, String)>,
        ) -> bool {
            let mut changed = false;
            for step in steps {
                if let (Some(name), Some(old_v)) = (step.ritual.as_ref(), step.version) {
                    if let Some((new_v, new_hash)) = remapped.get(&(name.clone(), old_v)) {
                        if *new_v != old_v {
                            step.version = Some(*new_v);
                            changed = true;
                        }
                        if step.hash.as_deref().is_some_and(|h| h != new_hash.as_str()) {
                            step.hash = Some(new_hash.clone());
                            changed = true;
                        }
                    }
                }
                for sub in step.child_blocks_mut() {
                    if rewrite_child_refs(sub, remapped) {
                        changed = true;
                    }
                }
            }
            changed
        }

        // Inscribe missing or changed rituals in topological order (children
        // first, root last), and record the author's evidence, as one
        // change: a pack is saved whole or not at all.
        let now = now_ms();
        let mut reactivated_total = 0usize;
        self.db.tx(|tx| {
            // What was current for each name before this pack, and where
            // the pack's last version of it is in `inscribed`.
            let mut was_current: BTreeMap<&str, Option<String>> = BTreeMap::new();
            let mut last_saved: BTreeMap<&str, usize> = BTreeMap::new();
            let mut remapped: BTreeMap<(String, u32), (u32, String)> = BTreeMap::new();
            for pr in &all_rituals {
                let mut def = pr.definition.clone();
                let mut rewritten = rewrite_child_refs(&mut def.steps, &remapped);
                if rewrite_child_refs(&mut def.finally, &remapped) {
                    rewritten = true;
                }
                let local_hash = if rewritten {
                    ritual::content_hash(&def)
                } else {
                    pr.hash.clone()
                };

                let existing = Store::ritual_in(tx, &pr.name, None)?;
                was_current
                    .entry(pr.name.as_str())
                    .or_insert_with(|| existing.as_ref().map(|(_, h, _)| h.clone()));
                if let Some((existing_v, existing_h, _)) = existing {
                    if existing_h == local_hash {
                        remapped.insert((pr.name.clone(), pr.version), (existing_v, existing_h.clone()));
                        inscribed.push(json!({"ritual": pr.name, "version": existing_v, "hash": existing_h, "status": "unchanged"}));
                        continue;
                    }
                    // Checked again here: a save since the check above
                    // is not replaced without `replace`.
                    if !replace && !last_saved.contains_key(pr.name.as_str()) {
                        return Err(RpcErr::conflict(format!(
                            "ritual `{}` already exists locally at v{existing_v} with a different hash; pass `replace` to save a new version",
                            pr.name
                        )));
                    }
                }
                let next_v = Store::next_ritual_version(tx, &pr.name)?;
                let def_json = serde_json::to_string(&def).unwrap_or_default();
                tx.execute(
                    "INSERT INTO rituals (name, version, hash, def, created) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![pr.name, next_v, local_hash, def_json, now],
                )?;
                remapped.insert((pr.name.clone(), pr.version), (next_v, local_hash.clone()));
                last_saved.insert(pr.name.as_str(), inscribed.len());
                inscribed.push(json!({"ritual": pr.name, "version": next_v, "hash": local_hash,
                    "status": "inscribed", "reactivated_grants": 0}));
            }
            // Grants never travel, but ones made here earlier for the
            // content that is now current apply to it again. Counted once
            // per name, for what the pack leaves current, and only when
            // that differs from what was current before.
            for (name, at) in &last_saved {
                let now_current = inscribed[*at]["hash"].as_str().unwrap_or_default().to_string();
                if was_current.get(name).and_then(Option::as_deref) == Some(now_current.as_str()) {
                    continue;
                }
                let reactivated = Store::grant_bindings(tx, name)?
                    .iter()
                    .filter(|(_, bound)| bound.as_deref() == Some(now_current.as_str()))
                    .count();
                reactivated_total += reactivated;
                inscribed[*at]["reactivated_grants"] = json!(reactivated);
            }
            for ev in &pack.manifest.evidence {
                let ev_json = serde_json::to_string(ev).unwrap_or_default();
                tx.execute(
                    "INSERT OR REPLACE INTO reliquary_evidence (ritual, version, author_key, pack_hash, evidence_json, imported)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        ev.ritual,
                        ev.version,
                        pack.manifest.author_key,
                        pack.manifest_hash,
                        ev_json,
                        now,
                    ],
                )?;
            }
            // The reply carries all of this. If it could not be sent, the
            // pack would be saved with nothing said of the grants it
            // brought back: so it is measured before the save is kept.
            let requires: Vec<String> = pack.manifest.root.definition.requires.iter()
                .flat_map(Requirement::atoms).map(|g| g.describe()).collect();
            let reply = serde_json::to_string(&json!([&inscribed, &effects, requires])).unwrap_or_default();
            if reply.len() > PACK_REPLY_BYTES {
                return Err(RpcErr::invalid(format!(
                    "this pack's report would be {} bytes, more than the {PACK_REPLY_BYTES} that can be sent back; nothing was saved",
                    reply.len()
                )));
            }
            Ok(())
        })?;

        // Compute missing grants on the root ritual (grants never travel).
        let grants = self.grants_for(&pack.manifest.root.name, &pack.manifest.root.hash)?;
        let missing: Vec<String> = pack
            .manifest
            .root
            .definition
            .requires
            .iter()
            .flat_map(Requirement::atoms)
            .filter(|n| !grants.iter().any(|g| g.covers(n)))
            .map(|g| g.describe())
            .collect();

        Ok(json!({
            "pack": pack.manifest.name,
            "version": pack.manifest.version,
            "hash": pack.manifest_hash,
            "author_key": pack.manifest.author_key,
            "author_id": trusted.id(),
            "inscribed": inscribed,
            "effects": effects,
            "missing_grants": missing,
            "author_claimed_evidence": pack.manifest.evidence.len(),
            "grants_transferred": false,
            "reactivated_grants": reactivated_total,
        }))
    }

    /// Handle signed peer reliquary reads (`reliquary_catalog`, `reliquary_fetch`).
    pub(super) fn dispatch_reliquary_peer(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcErr> {
        match method {
            "reliquary_catalog" => self.reliquary_local_catalog(),
            "reliquary_fetch" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct FetchArgs {
                    name: String,
                    #[serde(default)]
                    version: Option<u32>,
                }
                let p: FetchArgs = requests::decode_raw(params)?;
                let pack = self.load_local_pack(&p.name, p.version)?;
                serde_json::to_value(pack).map_err(|e| RpcErr::invalid(e.to_string()))
            }
            _ => Err(RpcErr::new(
                "not_authorized",
                4,
                format!("`{method}` is not a reliquary peer method"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_core(dir: &std::path::Path) -> Arc<Core> {
        let paths = Paths {
            config: dir.join("config"),
            state: dir.join("state"),
            runtime: dir.join("run"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::create_dir_all(&paths.runtime).unwrap();
        Core::open(paths).unwrap()
    }

    #[test]
    fn can_inscribe_bundled_ritual_named_hash() {
        let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let tmp = tempfile_dir("reliquary-keyword-name");
        let core = test_core(&tmp);
        let file = tmp.join("root.yaml");
        std::fs::write(&file, "ritual: root\nsteps:\n  - id: val\n    operation: data.get\n    arguments: {value: true, path: ''}\n").unwrap();
        core.inscribe(json!({"path":file})).unwrap();
        core.reliquary_publish(json!({"ritual":"root"})).unwrap();
        let mut manifest = core.load_local_pack("root", None).unwrap().manifest;
        let mut child = manifest.root.clone();
        child.name = "hash".to_string();
        child.definition.ritual = child.name.clone();
        child.hash = ritual::content_hash(&child.definition);
        manifest.children.push(child);
        let pack = reliquary::sign_pack(&core.key, manifest);
        let result = core.inscribe_verified_pack(&pack, &core.key.public(), false).unwrap();
        assert_eq!(result["grants_transferred"], false);
        let (_, hash, saved) = core.load_ritual("hash", None).unwrap().unwrap();
        assert_eq!(saved.ritual, "hash");
        assert_eq!(hash, pack.manifest.children[0].hash);
    }

    #[test]
    fn publish_export_import_inscribes_closure_without_grants() {
        let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let tmp = tempfile_dir("reliquary-closure");
        let a = test_core(&tmp.join("a"));
        let b = test_core(&tmp.join("b"));

        // Write a child + parent ritual with a mail requirement (never granted on B).
        let child_path = tmp.join("leaf.yaml");
        std::fs::write(
            &child_path,
            "ritual: leaf\ninputs:\n  x: {type: string}\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s1\n    operation: data.trim\n    arguments: {text: \"${inputs.x}\"}\nreturn:\n  out: \"${steps.s1.output}\"\n",
        )
        .unwrap();
        a.inscribe(json!({"path": child_path.to_str().unwrap()})).unwrap();

        let parent_path = tmp.join("root.yaml");
        std::fs::write(
            &parent_path,
            "ritual: root\ninputs:\n  x: {type: string}\nrequires:\n  - reagent: mail\n    action: locate\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: c1\n    ritual: leaf\n    arguments: {x: \"${inputs.x}\"}\n  - id: loc\n    operation: mail.locate\n    arguments: {message: \"${steps.c1.output.out}\"}\nreturn:\n  out: \"${steps.c1.output.out}\"\n",
        )
        .unwrap();
        a.inscribe(json!({"path": parent_path.to_str().unwrap()})).unwrap();
        // Grant mail.locate on A.
        a.grant(json!({"ritual": "root", "scopes": [{"reagent": "mail", "select": ["locate"]}]}))
            .unwrap();

        let pub_res = a.reliquary_publish(json!({"ritual": "root"})).unwrap();
        assert_eq!(pub_res["children"], 1);

        let pack_file = tmp.join("root.pack.json");
        a.reliquary_export(json!({"name": "root", "file": pack_file.to_str().unwrap()}))
            .unwrap();

        // Importing on B without pinning or passing key must fail.
        let err = b
            .reliquary_import(json!({"file": pack_file.to_str().unwrap()}))
            .unwrap_err();
        assert_eq!(err.exit, 15);

        // Importing with explicit key succeeds, inscribes both rituals, transfers zero grants.
        let imp = b
            .reliquary_import(json!({
                "file": pack_file.to_str().unwrap(),
                "key": a.key.public().text(),
            }))
            .unwrap();
        assert_eq!(imp["grants_transferred"], false);
        assert_eq!(imp["inscribed"].as_array().unwrap().len(), 2);
        assert!(b.load_ritual("leaf", None).unwrap().is_some());
        assert!(b.load_ritual("root", None).unwrap().is_some());
        assert!(b.grants_for("root", &b.load_ritual("root", None).unwrap().unwrap().1).unwrap().is_empty());
        assert_eq!(imp["missing_grants"].as_array().unwrap().len(), 1);
        assert_eq!(imp["reactivated_grants"], 0, "{imp}");

        // B grants the imported root, moves on to its own version, then
        // imports the pack again over it: the grant made for the pack's
        // content applies again, and the import says so.
        b.grant(json!({"ritual": "root", "scopes": [{"reagent": "mail", "select": ["locate"]}]}))
            .unwrap();
        let own_path = tmp.join("root-own.yaml");
        std::fs::write(
            &own_path,
            std::fs::read_to_string(&parent_path).unwrap().replace("ritual: root\n", "ritual: root\ndescription: B's own\n"),
        )
        .unwrap();
        b.inscribe(json!({"path": own_path.to_str().unwrap(), "replace": true})).unwrap();
        assert!(b.grants_for("root", &b.load_ritual("root", None).unwrap().unwrap().1).unwrap().is_empty());
        let again = b
            .reliquary_import(json!({
                "file": pack_file.to_str().unwrap(),
                "key": a.key.public().text(),
                "replace": true,
            }))
            .unwrap();
        assert_eq!(again["reactivated_grants"], 1, "{again}");
        assert_eq!(again["inscribed"][1]["reactivated_grants"], 1, "{again}");
        assert_eq!(b.grants_for("root", &b.load_ritual("root", None).unwrap().unwrap().1).unwrap().len(), 1);
    }

    fn tempfile_dir(label: &str) -> crate::store::test_support::TempDir {
        crate::store::test_support::TempDir::new(&format!("summonr-test-{label}"))
    }
}
