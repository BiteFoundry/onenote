//! Transient toast queue and leak-protected background task board
//! backed by [`bitefoundry_tui_chrome::toast`].

pub use bitefoundry_tui_chrome::toast::{
    TaskBoard, TaskEntry, TaskState, Toast, ToastLevel, ToastQueue, DEFAULT_TOAST_TTL,
    STALE_TASK_AFTER,
};

/// Backwards-compatible alias for [`ToastLevel`].
pub type ToastKind = ToastLevel;

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn toasts_deduplicate_and_expire_in_order() {
        let mut queue = ToastQueue::new();
        let t0 = Instant::now();
        queue.push(Toast {
            message: "Sync failed".to_string(),
            level: ToastKind::Error,
            created_at: t0,
            ttl: Duration::from_secs(4),
        });
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.current().unwrap().message, "Sync failed");

        queue.push(Toast {
            message: "Sync failed".to_string(),
            level: ToastKind::Error,
            created_at: t0 + Duration::from_secs(1),
            ttl: Duration::from_secs(4),
        });
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.next_expiry(), Some(t0 + Duration::from_secs(5)));

        queue.push(Toast {
            message: "Urgent".to_string(),
            level: ToastKind::Info,
            created_at: t0,
            ttl: Duration::from_secs(2),
        });
        assert_eq!(queue.next_expiry(), Some(t0 + Duration::from_secs(2)));
        assert!(queue.tick(t0 + Duration::from_secs(2)));
        assert_eq!(queue.len(), 1);
        assert!(queue.tick(t0 + Duration::from_secs(5)));
        assert!(queue.is_empty());
    }

    #[test]
    fn task_board_prunes_stale_tasks_after_120s() {
        let mut board = TaskBoard::new();
        let t0 = Instant::now();
        board.start_at("1", "history", t0);
        assert_eq!(board.first_running_at(t0).unwrap().label, "history");
        assert!(board.first_running_at(t0 + STALE_TASK_AFTER).is_none());
        board.finish("1");
        assert!(board.first_running().is_none());
        assert_eq!(board.last().unwrap().state, TaskState::Done);
    }
}
