use crate::snapshot::{FeedItem, ImpDot, Realm};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DemoEvent {
    pub at_ms: u64,
    pub familiar: String,
    #[serde(default)]
    pub who: Option<String>,
    pub kind: DemoKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DemoKind {
    Imps { cap: u32, at_work: u32 },
    Spoke { lit: bool },
    Feed { text: String },
}

pub fn parse_demo(jsonl: &str) -> Result<Vec<DemoEvent>, String> {
    let mut events = Vec::new();
    for (idx, raw) in jsonl.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let ev: DemoEvent = serde_json::from_str(line)
            .map_err(|e| format!("line {}: {e}", idx + 1))?;
        if let DemoKind::Imps { cap, at_work } = ev.kind {
            if at_work > cap {
                return Err(format!(
                    "line {}: demo imps at_work ({at_work}) exceeds cap ({cap})",
                    idx + 1
                ));
            }
        }
        events.push(ev);
    }
    events.sort_by_key(|e| e.at_ms);
    Ok(events)
}

pub fn script_duration_ms(script: &[DemoEvent]) -> u64 {
    script
        .iter()
        .map(|e| e.at_ms)
        .max()
        .map(|max_at| max_at.saturating_add(1_000))
        .unwrap_or(0)
}

pub fn apply_demo(realm: &mut Realm, script: &[DemoEvent], t_ms: u64) {
    realm.demo = true;
    realm.demo_feed.clear();
    for slot in &mut realm.slots {
        slot.demo_imps.clear();
        slot.demo_spoke_lit = false;
    }

    let duration = script_duration_ms(script);
    if duration == 0 {
        return;
    }
    let t_local = t_ms % duration;

    let slot_index: HashMap<String, usize> = realm
        .slots
        .iter()
        .enumerate()
        .map(|(i, s)| (s.familiar.clone(), i))
        .collect();

    let mut events: Vec<&DemoEvent> = script.iter().filter(|e| e.at_ms <= t_local).collect();
    events.sort_by_key(|e| e.at_ms);

    for ev in events {
        match &ev.kind {
            DemoKind::Imps { cap, at_work } => {
                if let Some(&idx) = slot_index.get(&ev.familiar) {
                    realm.slots[idx].demo_imps = vec![ImpDot {
                        cap: *cap,
                        at_work: *at_work,
                    }];
                }
            }
            DemoKind::Spoke { lit } => {
                if let Some(&idx) = slot_index.get(&ev.familiar) {
                    realm.slots[idx].demo_spoke_lit = *lit;
                }
            }
            DemoKind::Feed { text } => {
                let who = ev.who.clone().unwrap_or_else(|| {
                    slot_index
                        .get(&ev.familiar)
                        .map(|&idx| realm.slots[idx].name.clone())
                        .unwrap_or_else(|| ev.familiar.clone())
                });
                realm.demo_feed.push(FeedItem {
                    at_ms: ev.at_ms as i64,
                    who,
                    text: text.clone(),
                });
            }
        }
    }

    realm
        .demo_feed
        .sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then_with(|| b.text.cmp(&a.text)));
    realm.demo_feed.truncate(12);
}
