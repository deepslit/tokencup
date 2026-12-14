use std::cmp::Reverse;

use serde::Serialize;
use tokencup_model::{Harness, QuotaWindowKind};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    pub today_cost_usd: f64,
    pub today_tokens: u64,
    pub output_tokens_per_sec: f64,
    pub active_sessions: u64,
    pub project: Option<Project>,
    pub quotas: Vec<Quota>,
    pub last_event_ms: Option<i64>,
    #[serde(skip)]
    pub has_today_cost: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Project {
    pub id: String,
    pub name: String,
    pub today_cost_usd: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Quota {
    pub harness: Harness,
    pub label: String,
    pub used_percent: f64,
    pub resets_at_ms: Option<i64>,
    #[serde(skip)]
    pub kind: QuotaWindowKind,
    #[serde(skip)]
    pub order: Option<(u8, Reverse<u32>)>,
    #[serde(skip)]
    pub subscription: usize,
    #[serde(skip)]
    pub shows_reset: bool,
}

impl Quota {
    fn label(&self) -> &str {
        match self.kind {
            QuotaWindowKind::Weekly if self.label.eq_ignore_ascii_case("weekly") => "7d",
            _ => &self.label,
        }
    }

    fn text(&self, left: u8, color: bool, now_ms: i64) -> String {
        let mut text = format!("{} {left}%", single_line(self.label()));
        if let Some(reset) = self.countdown(now_ms) {
            text.push_str(&reset);
        }
        if color {
            let code = match left {
                0..=9 => 31,
                10..=20 => 33,
                _ => 32,
            };
            text = format!("\x1b[{code}m{text}\x1b[0m");
        }
        text
    }

    fn countdown(&self, now_ms: i64) -> Option<String> {
        let reset = self
            .resets_at_ms
            .filter(|&reset| self.shows_reset && reset > now_ms)?;
        let minutes = reset.saturating_sub(now_ms) / 60_000;
        Some(if minutes < 60 {
            format!(" ↻{minutes}m")
        } else {
            format!(" ↻{}h{:02}m", minutes / 60, minutes % 60)
        })
    }
}

pub(crate) fn use_color(no_color: bool, env_no_color: bool, tty: bool, claude: bool) -> bool {
    !no_color && !env_no_color && (tty || claude)
}

impl Status {
    pub(crate) fn render(
        &self,
        format: &str,
        color: bool,
        now_ms: i64,
    ) -> serde_json::Result<String> {
        match format {
            "json" => serde_json::to_string(self),
            "line" => Ok(self.line(color, now_ms)),
            template => Ok(self.template(template, color, now_ms)),
        }
    }

    fn line(&self, color: bool, now_ms: i64) -> String {
        let mut parts = Vec::new();
        if let Some(project) = &self.project {
            parts.push(format!(
                "{} {}",
                single_line(&project.name),
                money(project.today_cost_usd)
            ));
        }
        if self.has_today_cost {
            let cost = money(self.today_cost_usd);
            parts.push(if self.project.is_some() {
                format!("today {cost}")
            } else {
                format!("{cost} today")
            });
        }
        if let Some((quota, left)) = self.tightest(None, now_ms) {
            parts.push(quota.text(left, color, now_ms));
            if !quota.shows_reset {
                if let Some(window) = self
                    .quotas
                    .iter()
                    .find(|window| window.subscription == quota.subscription && window.shows_reset)
                {
                    if let Some(reset) = window.countdown(now_ms) {
                        parts.push(format!("{}{reset}", single_line(window.label())));
                    }
                }
            }
        }
        if self.output_tokens_per_sec > 0.0 {
            parts.push(format!("{} tok/s", rate(self.output_tokens_per_sec)));
        }
        parts.join(" · ")
    }

    fn tightest(&self, kind: Option<QuotaWindowKind>, now_ms: i64) -> Option<(&Quota, u8)> {
        self.quotas
            .iter()
            .filter(|quota| {
                kind.as_ref().is_none_or(|kind| *kind == quota.kind)
                    && quota.resets_at_ms.is_none_or(|reset| reset > now_ms)
            })
            .filter_map(|quota| quota.order.map(|order| (quota, order)))
            .min_by_key(|(_, order)| *order)
            .map(|(quota, (left, _))| (quota, left))
    }

    fn template(&self, mut template: &str, color: bool, now_ms: i64) -> String {
        let mut output = String::new();
        while let Some((literal, after_open)) = template.split_once('{') {
            let Some((name, tail)) = after_open.split_once('}') else {
                break;
            };
            output.push_str(literal);
            let value = match name {
                "today_cost" => money(self.today_cost_usd),
                "today_tokens" => self.today_tokens.to_string(),
                "output_tokens_per_sec" => rate(self.output_tokens_per_sec),
                "active_sessions" => self.active_sessions.to_string(),
                "project" => self
                    .project
                    .as_ref()
                    .map(|p| single_line(&p.name))
                    .unwrap_or_default(),
                "project_id" => self
                    .project
                    .as_ref()
                    .map(|p| single_line(&p.id))
                    .unwrap_or_default(),
                "project_cost" => self
                    .project
                    .as_ref()
                    .map(|p| money(p.today_cost_usd))
                    .unwrap_or_default(),
                "quota_5h" | "quota_7d" => {
                    let kind = if name == "quota_5h" {
                        QuotaWindowKind::FiveHour
                    } else {
                        QuotaWindowKind::Weekly
                    };
                    self.tightest(Some(kind), now_ms)
                        .map(|(quota, left)| quota.text(left, color, now_ms))
                        .unwrap_or_default()
                }
                "last_event_ms" => self
                    .last_event_ms
                    .map(|ms| ms.to_string())
                    .unwrap_or_default(),
                _ => format!("{{{name}}}"),
            };
            output.push_str(&value);
            template = tail;
        }
        output.push_str(template);
        output
    }
}

fn money(usd: f64) -> String {
    format!("${usd:.2}")
}

fn rate(tokens: f64) -> String {
    if tokens > 0.0 && tokens < 1.0 {
        format!("{tokens:.2}")
    } else {
        format!("{tokens:.0}")
    }
}

pub(crate) fn single_line(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
