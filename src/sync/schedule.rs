use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use crate::{config::AppConfig, graph::AutomaticRequestBudget};

use super::{
    FocusTarget, AUTO_HOURLY_BUDGET, AUTO_HOURLY_HARD_CAP, DEEP_IDLE_THRESHOLD_SECS,
    DEFAULT_ACTIVE_SECTION_POLL_MS, DEFAULT_OPEN_PAGE_POLL_MS, HIERARCHY_HOURLY_BUDGET,
    IDLE_THRESHOLD_SECS, MAX_BUDGETED_HIERARCHY_SECS, MIN_BUDGETED_HIERARCHY_SECS,
    OVERLAP_COALESCE_MS, SECTION_COALESCE_MS,
};

/// Deterministic quota-aware polling and deduplication scheduler shared by `run_sync_loop`
/// and virtual-clock tests.
#[derive(Debug)]
pub(crate) struct SyncScheduleState {
    pub(super) open_page_ms: u64,
    base_hierarchy_ms: u64,
    accelerated_intervals: bool,
    pub(crate) next_page_poll_at: Instant,
    pub(crate) next_section_poll_at: Instant,
    pub(crate) next_hierarchy_poll_at: Instant,
    last_section_cost: u64,
    last_hierarchy_cost: u64,
    pub(super) automatic_budget: AutomaticRequestBudget,
    last_page_hydrate_at: HashMap<String, Instant>,
    last_section_fetch_at: HashMap<String, Instant>,
}

impl SyncScheduleState {
    pub(crate) fn new(config: &AppConfig, now: Instant) -> Self {
        let open_page_ms = if config.active_poll_ms == 10_000
            && config.hierarchy_poll_ms == DEFAULT_ACTIVE_SECTION_POLL_MS
        {
            // The 0.1.1 default was serialized when a TUI preference was saved.
            DEFAULT_OPEN_PAGE_POLL_MS
        } else {
            config.active_poll_ms.max(2_000)
        };
        let base_hierarchy_ms = config.hierarchy_poll_ms.max(15_000);
        let accelerated_intervals = open_page_ms < DEFAULT_OPEN_PAGE_POLL_MS
            || config.hierarchy_poll_ms < DEFAULT_ACTIVE_SECTION_POLL_MS;
        let mut s = Self {
            open_page_ms,
            base_hierarchy_ms,
            accelerated_intervals,
            next_page_poll_at: now,
            next_section_poll_at: now,
            next_hierarchy_poll_at: now,
            last_section_cost: 1,
            last_hierarchy_cost: 3,
            automatic_budget: AutomaticRequestBudget::default(),
            last_page_hydrate_at: HashMap::new(),
            last_section_fetch_at: HashMap::new(),
        };
        s.next_page_poll_at = now + s.open_page_interval();
        s.next_section_poll_at = now + s.active_section_interval(Duration::ZERO);
        s.next_hierarchy_poll_at = now + s.hierarchy_interval(Duration::ZERO);
        s
    }

    pub(crate) fn open_page_interval(&self) -> Duration {
        Duration::from_millis(self.open_page_ms)
    }

    pub(crate) fn active_section_interval(&self, idle: Duration) -> Duration {
        if self.accelerated_intervals {
            return Duration::from_millis(self.open_page_ms);
        }
        let base_secs = (DEFAULT_ACTIVE_SECTION_POLL_MS / 1000)
            .saturating_mul(self.last_section_cost.max(1))
            .min(600);
        let secs = if idle.as_secs() >= DEEP_IDLE_THRESHOLD_SECS {
            base_secs.saturating_mul(2).min(600)
        } else {
            base_secs
        };
        Duration::from_secs(secs)
    }

    pub(crate) fn hierarchy_interval(&self, idle: Duration) -> Duration {
        if self.accelerated_intervals {
            let base = Duration::from_millis(self.base_hierarchy_ms);
            return if idle.as_secs() >= IDLE_THRESHOLD_SECS {
                base.saturating_mul(2)
            } else {
                base
            };
        }
        let cost = self.last_hierarchy_cost.max(3);
        let adaptive_secs = cost.saturating_mul(3_600).div_ceil(HIERARCHY_HOURLY_BUDGET);
        let base_secs = adaptive_secs
            .max(self.base_hierarchy_ms / 1_000)
            .max(MIN_BUDGETED_HIERARCHY_SECS);
        let mult = if idle.as_secs() >= DEEP_IDLE_THRESHOLD_SECS {
            3
        } else if idle.as_secs() >= IDLE_THRESHOLD_SECS {
            2
        } else {
            1
        };
        Duration::from_secs(
            base_secs
                .saturating_mul(mult)
                .min(MAX_BUDGETED_HIERARCHY_SECS),
        )
    }

    pub(super) fn can_run_page_poll(&self, now: Instant) -> bool {
        self.automatic_budget.used(now) < AUTO_HOURLY_HARD_CAP
    }

    pub(super) fn can_run_section_poll(&self, now: Instant) -> bool {
        self.automatic_budget.used(now) + self.last_section_cost.max(1) as usize
            <= AUTO_HOURLY_BUDGET
    }

    pub(super) fn can_run_hierarchy_poll(&self, now: Instant) -> bool {
        self.automatic_budget.used(now) + self.last_hierarchy_cost.max(3) as usize
            <= AUTO_HOURLY_BUDGET
    }

    pub(crate) fn next_wakeup(&self, focus: &FocusTarget) -> Instant {
        let mut earliest = self.next_hierarchy_poll_at;
        if focus.page_key.is_some() && self.next_page_poll_at < earliest {
            earliest = self.next_page_poll_at;
        }
        if focus.section_key.is_some() && self.next_section_poll_at < earliest {
            earliest = self.next_section_poll_at;
        }
        earliest
    }

    pub(crate) fn should_coalesce_page_hydrate(&self, page_key: &str, now: Instant) -> bool {
        self.last_page_hydrate_at.get(page_key).is_some_and(|t| {
            now.saturating_duration_since(*t) < Duration::from_millis(OVERLAP_COALESCE_MS)
        })
    }

    pub(crate) fn should_coalesce_section_fetch(&self, section_key: &str, now: Instant) -> bool {
        self.last_section_fetch_at
            .get(section_key)
            .is_some_and(|t| {
                now.saturating_duration_since(*t) < Duration::from_millis(SECTION_COALESCE_MS)
            })
    }

    pub(crate) fn mark_page_hydrated(&mut self, page_key: &str, now: Instant, is_focused: bool) {
        self.last_page_hydrate_at.insert(page_key.to_string(), now);
        if is_focused {
            self.next_page_poll_at = now + self.open_page_interval();
        }
    }

    pub(crate) fn mark_section_fetched(
        &mut self,
        section_key: &str,
        now: Instant,
        is_focused: bool,
        idle: Duration,
        http_cost: u64,
    ) {
        self.last_section_fetch_at
            .insert(section_key.to_string(), now);
        if is_focused {
            if http_cost > 0 {
                self.last_section_cost = http_cost;
            }
            self.next_section_poll_at = now + self.active_section_interval(idle);
        }
    }

    pub(crate) fn mark_hierarchy_synced(
        &mut self,
        synced_sections: &HashSet<String>,
        now: Instant,
        focus: &FocusTarget,
        idle: Duration,
        http_cost: u64,
    ) {
        for sk in synced_sections {
            self.last_section_fetch_at.insert(sk.clone(), now);
        }
        if http_cost > 0 {
            self.last_hierarchy_cost = http_cost;
        }
        self.next_hierarchy_poll_at = now + self.hierarchy_interval(idle);
        if let Some(sec_key) = focus.section_key.as_deref() {
            if synced_sections.contains(sec_key) {
                self.next_section_poll_at = now + self.active_section_interval(idle);
            }
        }
    }
}
