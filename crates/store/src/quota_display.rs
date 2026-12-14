//! Shared display rules for stored quota windows.

use std::cmp::Reverse;

use tokencup_model::{QuotaWindow, QuotaWindowKind};

pub fn remaining_percent(used_percent: f64) -> u8 {
    (100.0 - used_percent).clamp(0.0, 100.0).round() as u8
}

/// Least remaining first. At the shown precision, a longer window breaks a tie.
pub fn display_order(window: &QuotaWindow) -> Option<(u8, Reverse<u32>)> {
    (window.used_percent.is_finite() && !is_per_model(window)).then(|| {
        (
            remaining_percent(window.used_percent),
            Reverse(period_minutes(window)),
        )
    })
}

/// Of the subscription's current resets, the latest empty window takes priority.
pub fn reset_to_show(windows: &[QuotaWindow], now_ms: i64) -> Option<&QuotaWindow> {
    windows
        .iter()
        .filter_map(|window| {
            let reset = window.resets_at_ms.filter(|&reset| reset > now_ms)?;
            let (left, period) = display_order(window)?;
            let order = if left == 0 {
                (left, Reverse(reset), Reverse(0))
            } else {
                (left, Reverse(0), period)
            };
            Some((window, order))
        })
        .min_by_key(|(_, order)| *order)
        .map(|(window, _)| window)
}

fn is_per_model(window: &QuotaWindow) -> bool {
    use QuotaWindowKind::*;
    matches!(window.kind, WeeklyOpus | WeeklySonnet)
        || (window.kind == Other
            && before_weekly(&window.label).is_some_and(|prefix| {
                prefix
                    .as_bytes()
                    .last()
                    .is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
            }))
}

fn before_weekly(label: &str) -> Option<&str> {
    let (prefix, suffix) = label.split_at_checked(label.len().checked_sub("weekly".len())?)?;
    suffix.eq_ignore_ascii_case("weekly").then_some(prefix)
}

fn period_minutes(window: &QuotaWindow) -> u32 {
    use QuotaWindowKind::*;
    if let Some(minutes) = window.window_minutes.filter(|&minutes| minutes > 0) {
        return minutes;
    }
    match window.kind {
        FiveHour => 5 * 60,
        Daily => 24 * 60,
        Weekly | WeeklyOpus | WeeklySonnet => 7 * 24 * 60,
        Monthly => 30 * 24 * 60,
        Other => {
            let label = &window.label;
            if label
                .trim()
                .strip_prefix('3')
                .is_some_and(|suffix| suffix.trim_start().eq_ignore_ascii_case("h"))
            {
                3 * 60
            } else if before_weekly(label).is_some() {
                7 * 24 * 60
            } else if label
                .as_bytes()
                .windows(6)
                .any(|word| word.eq_ignore_ascii_case(b"credit"))
            {
                30 * 24 * 60
            } else {
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use QuotaWindowKind::{FiveHour, Other, Weekly, WeeklyOpus, WeeklySonnet};

    const NOW: i64 = 1_800_000_000_000;
    const HOUR: i64 = 3_600_000;

    fn window(kind: QuotaWindowKind, label: &str, used: f64, hours: i64) -> QuotaWindow {
        QuotaWindow {
            kind,
            label: label.into(),
            used_percent: used,
            resets_at_ms: Some(NOW + hours * HOUR),
            window_minutes: None,
            scope: None,
        }
    }

    #[test]
    fn a_single_weekly_window_supplies_the_reset() {
        let windows = [window(Weekly, "Weekly", 20.0, 30)];
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[0]));
    }

    #[test]
    fn the_least_remaining_wins_and_rounded_ties_favor_the_longer_window() {
        let mut windows = [
            window(FiveHour, "5h", 90.0, 2),
            window(Weekly, "Weekly", 40.0, 50),
        ];
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[0]));
        windows[1].used_percent = 95.0;
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[1]));
        windows[1].used_percent = 89.8;
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[1]));
        windows[0].window_minutes = Some(20_000);
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[0]));
    }

    #[test]
    fn a_window_rounded_to_empty_supplies_the_reset() {
        let windows = [
            window(FiveHour, "5h", 40.0, 1),
            window(Weekly, "Weekly", 99.6, 50),
        ];
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[1]));
        assert_eq!(remaining_percent(99.4), 1);
        assert_eq!(remaining_percent(120.0), 0);
        assert_eq!(remaining_percent(-10.0), 100);
    }

    #[test]
    fn all_empty_windows_use_the_latest_reset_across_pools() {
        let mut windows = [
            window(FiveHour, "Gemini 5h", 100.0, 60),
            window(Weekly, "Claude weekly", 100.0, 50),
        ];
        windows[0].scope = Some("Gemini".into());
        windows[1].scope = Some("Claude".into());
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[0]));
        windows[0].resets_at_ms = Some(NOW + HOUR);
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[1]));
    }

    #[test]
    fn stale_and_missing_resets_are_skipped() {
        let mut windows = [
            window(Weekly, "Weekly", 100.0, -1),
            window(FiveHour, "5h", 60.0, 1),
        ];
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[1]));
        windows[0].resets_at_ms = Some(NOW);
        windows[1].resets_at_ms = None;
        assert_eq!(reset_to_show(&windows, NOW), None);
        assert_eq!(reset_to_show(&[], NOW), None);
    }

    #[test]
    fn per_model_windows_are_excluded() {
        let windows = [
            window(WeeklyOpus, "Opus", 100.0, 100),
            window(WeeklySonnet, "Sonnet", 100.0, 100),
            window(Other, "Gemini Argon WEEKLY", 100.0, 100),
            window(FiveHour, "5h", 30.0, 2),
        ];
        assert_eq!(reset_to_show(&windows, NOW), Some(&windows[3]));
    }
}
