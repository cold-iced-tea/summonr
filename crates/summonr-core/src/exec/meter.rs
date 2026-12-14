//! Meter: resource ceilings, charging and checks for one summon.

use super::*;

impl Meter {
    pub fn new(e: &ritual::Mana) -> Meter {
        let time = e.time_ms();
        let cost = e.cost_microusd();
        let limit_error = time.as_ref().err().or_else(|| cost.as_ref().err()).cloned();
        Meter {
            limit_error,
            max_requests: e.requests,
            max_tool_calls: e.tool_calls,
            max_items: e.items,
            tool_calls: AtomicU64::new(0),
            items: AtomicU64::new(0),
            max_tokens: e.tokens,
            max_cost_microusd: cost.ok().flatten(),
            deadline: time.ok().flatten().map(|ms| {
                Instant::now()
                    .checked_add(Duration::from_millis(ms))
                    .unwrap_or_else(Instant::now)
            }),
            requests: AtomicU64::new(0),
            tokens: AtomicU64::new(0),
            cost_microusd: AtomicU64::new(0),
            cost_known: AtomicBool::new(true),
            impure: AtomicU64::new(0),
            spent_by: Mutex::default(),
            deadline_is_default: false,
        }
    }

    /// Note that `site` spent `n` of `axis` under this meter.
    pub(crate) fn note_spent(&self, axis: &'static str, site: &str, n: u64) {
        if n == 0 {
            return;
        }
        let mut by = self.spent_by.lock().unwrap();
        let slot = by.entry((axis, site.to_string())).or_insert(0);
        *slot = slot.saturating_add(n);
    }

    /// `; most spent by A (n), B (m)`: the top three sites for `axis`, or
    /// nothing when none is recorded.
    pub(crate) fn top_spenders(&self, axis: &str) -> String {
        let by = self.spent_by.lock().unwrap();
        let mut top: Vec<(&str, u64)> = by
            .iter()
            .filter(|((a, _), _)| *a == axis)
            .map(|((_, site), n)| (site.as_str(), *n))
            .collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        if top.is_empty() {
            return String::new();
        }
        let named: Vec<String> = top.iter().take(3).map(|(site, n)| format!("{site} ({n})")).collect();
        format!("; most spent by {}", named.join(", "))
    }

    pub(super) fn merge_spent(&self, other: &Meter) {
        let theirs = other.spent_by.lock().unwrap().clone();
        for ((axis, site), n) in theirs {
            self.note_spent(axis, &site, n);
        }
    }

    pub(crate) fn check_limits(&self) -> Result<(), Fail> {
        match &self.limit_error {
            Some(error) => Err(Fail::Invalid(error.clone())),
            None => Ok(()),
        }
    }

    pub(crate) fn check(&self) -> Result<(), Fail> {
        self.check_limits()?;
        if let Some(limit) = self
            .max_requests
            .filter(|&m| self.requests.load(Ordering::SeqCst) >= m)
        {
            return Err(Fail::Exhausted(format!(
                "request limit of {limit} reached"
            )));
        }
        if let Some(limit) = self
            .max_tokens
            .filter(|&m| self.tokens.load(Ordering::SeqCst) >= m)
        {
            return Err(Fail::Exhausted(format!(
                "token limit of {limit} reached"
            )));
        }
        if let Some(limit) = self
            .max_cost_microusd
            .filter(|&m| self.cost_microusd.load(Ordering::SeqCst) >= m)
        {
            return Err(Fail::Exhausted(format!(
                "cost limit of {} reached",
                crate::util::fmt_cost_microusd(limit)
            )));
        }
        self.check_time()
    }

    pub(super) fn check_time(&self) -> Result<(), Fail> {
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Fail::Exhausted(if self.deadline_is_default {
                "time limit reached (limits.run_time; the ritual sets no mana.time)".into()
            } else {
                "time limit reached".into()
            }));
        }
        Ok(())
    }

    /// Unlike request admission, equality is valid for a completed response.
    /// Reject an overrun even on the final request, before its output is used.
    pub(crate) fn check_usage(&self) -> Result<(), Fail> {
        self.check_limits()?;
        if let Some(limit) = self
            .max_tokens
            .filter(|&m| self.tokens.load(Ordering::SeqCst) > m)
        {
            return Err(Fail::Exhausted(format!(
                "reported token usage exceeded limit of {limit}"
            )));
        }
        if let Some(limit) = self
            .max_cost_microusd
            .filter(|&m| self.cost_microusd.load(Ordering::SeqCst) > m)
        {
            return Err(Fail::Exhausted(format!(
                "reported cost exceeded limit of {}",
                crate::util::fmt_cost_microusd(limit)
            )));
        }
        self.check_time()
    }

    /// Whether a declared price fits under this meter's cost ceiling.
    pub(crate) fn admits_cost(&self, price: u64) -> bool {
        self.max_cost_microusd
            .is_none_or(|max| self.cost_microusd.load(Ordering::SeqCst).saturating_add(price) <= max)
    }

    pub(crate) fn record_inference(&self, tokens: u64, cost: Option<u64>) {
        self.tokens.fetch_add(tokens, Ordering::SeqCst);
        if let Some(cost) = cost {
            self.cost_microusd.fetch_add(cost, Ordering::SeqCst);
        } else {
            self.cost_known.store(false, Ordering::SeqCst);
        }
    }
}
