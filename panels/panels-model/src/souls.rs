//! Souls: when the panel sees a run end between two reads of the core, the run's
//! soul leaves its familiar and drifts down to the graveyard plain, where it rests
//! as an ember. Nothing here is invented outside demo mode: a soul falls only for a
//! run that was active in one read and ended in the next.
use crate::snapshot::Realm;

/// Seconds a soul takes to reach the plain.
pub const FALL_S: f32 = 5.5;
/// Demo souls fall this often.
const DEMO_EVERY_S: f32 = 3.2;
/// Demo embers kept on the plain at once.
const DEMO_KEEP: usize = 24;
const DEMO_OUTCOMES: [&str; 4] = ["returned", "returned", "failed", "cancelled"];

#[derive(Debug, Clone, PartialEq)]
pub struct Soul {
    pub id: String,
    pub ritual: String,
    pub familiar: Option<String>,
    pub outcome: String,
    /// Panel time (seconds) when the soul left its familiar.
    pub released: f32,
    pub demo: bool,
}

/// An invented ember, aged in seconds rather than hours so the fade can be watched.
#[derive(Debug, Clone, PartialEq)]
pub struct DemoEmber {
    pub id: String,
    pub ritual: String,
    pub familiar: Option<String>,
    pub outcome: String,
    pub landed: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Souls {
    pub falling: Vec<Soul>,
    pub demo_embers: Vec<DemoEmber>,
    next_demo: f32,
    demo_count: u32,
}

impl Souls {
    /// Releases a soul for every run active in `before` that has ended in `after`.
    pub fn observe(&mut self, before: &Realm, after: &Realm, t: f32) {
        for run in &after.graveyard_runs {
            let was_active = before.active_runs.iter().any(|a| a.id == run.id);
            let already = self.falling.iter().any(|s| s.id == run.id);
            if was_active && !already {
                self.falling.push(Soul {
                    id: run.id.clone(),
                    ritual: run.ritual.clone(),
                    familiar: run.familiar.clone(),
                    outcome: run.outcome.clone(),
                    released: t,
                    demo: false,
                });
            }
        }
    }

    /// Lands souls that have finished falling; in demo mode, releases invented ones.
    pub fn tick(&mut self, realm: &Realm, t: f32) {
        let (landed, falling): (Vec<_>, Vec<_>) = std::mem::take(&mut self.falling)
            .into_iter()
            .partition(|s| t - s.released >= FALL_S);
        self.falling = falling;
        for soul in landed.into_iter().filter(|s| s.demo) {
            self.demo_embers.push(DemoEmber {
                id: soul.id,
                ritual: soul.ritual,
                familiar: soul.familiar,
                outcome: soul.outcome,
                landed: t,
            });
        }
        if self.demo_embers.len() > DEMO_KEEP {
            let excess = self.demo_embers.len() - DEMO_KEEP;
            self.demo_embers.drain(..excess);
        }

        if !realm.demo {
            self.falling.retain(|s| !s.demo);
            self.demo_embers.clear();
            self.next_demo = t;
            return;
        }
        if t >= self.next_demo {
            self.next_demo = t + DEMO_EVERY_S;
            let host = realm.slots.iter().find(|s| !s.revoked);
            let n = self.demo_count;
            self.demo_count += 1;
            self.falling.push(Soul {
                id: format!("demo-{n}"),
                ritual: "invented".into(),
                familiar: host.map(|s| s.familiar.clone()),
                outcome: DEMO_OUTCOMES[n as usize % DEMO_OUTCOMES.len()].into(),
                released: t,
                demo: true,
            });
        }
    }
}
