use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitWindow {
    pub used_percent: f64,
    pub window_duration_mins: Option<u64>,
    pub resets_at: Option<i64>,
}

impl RateLimitWindow {
    pub fn remaining_percent(&self) -> f32 {
        (100.0 - self.used_percent).clamp(0.0, 100.0) as f32
    }

    pub fn reset_time_label(&self) -> String {
        self.resets_at
            .and_then(|timestamp| DateTime::<Utc>::from_timestamp(timestamp, 0))
            .map(|time| time.with_timezone(&Local).format("%H:%M").to_string())
            .unwrap_or_else(|| "--:--".to_string())
    }

    pub fn countdown_label(&self, now: DateTime<Utc>) -> String {
        let Some(reset) = self
            .resets_at
            .and_then(|timestamp| DateTime::<Utc>::from_timestamp(timestamp, 0))
        else {
            return "waiting".to_string();
        };
        let seconds = (reset - now).num_seconds().max(0);
        let days = seconds / 86_400;
        let hours = (seconds % 86_400) / 3_600;
        let minutes = (seconds % 3_600) / 60;
        if days > 0 {
            format!("{days}d {hours}h")
        } else if hours > 0 {
            format!("{hours}h {minutes}m")
        } else {
            format!("{minutes}m")
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitSnapshot {
    pub primary: Option<RateLimitWindow>,
    pub secondary: Option<RateLimitWindow>,
    #[serde(default)]
    pub rate_limit_reached_type: Option<String>,
}

impl RateLimitSnapshot {
    pub fn merge_sparse(&mut self, update: RateLimitSnapshot) {
        if let Some(primary) = update.primary {
            self.primary = Some(primary);
        }
        if let Some(secondary) = update.secondary {
            self.secondary = Some(secondary);
        }
        if update.rate_limit_reached_type.is_some() {
            self.rate_limit_reached_type = update.rate_limit_reached_type;
        }
    }
}

#[derive(Clone, Debug)]
pub enum ConnectionState {
    Connecting,
    Live,
    Offline(String),
}

#[derive(Clone, Debug)]
pub struct QuotaState {
    pub snapshot: RateLimitSnapshot,
    pub connection: ConnectionState,
    pub updated_at: Option<DateTime<Utc>>,
}

impl Default for QuotaState {
    fn default() -> Self {
        Self {
            snapshot: RateLimitSnapshot::default(),
            connection: ConnectionState::Connecting,
            updated_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_is_clamped() {
        assert_eq!(
            RateLimitWindow {
                used_percent: 25.0,
                ..Default::default()
            }
            .remaining_percent(),
            75.0
        );
        assert_eq!(
            RateLimitWindow {
                used_percent: 120.0,
                ..Default::default()
            }
            .remaining_percent(),
            0.0
        );
    }

    #[test]
    fn sparse_updates_do_not_clear_missing_windows() {
        let mut current = RateLimitSnapshot {
            primary: Some(RateLimitWindow {
                used_percent: 1.0,
                ..Default::default()
            }),
            secondary: Some(RateLimitWindow {
                used_percent: 2.0,
                ..Default::default()
            }),
            rate_limit_reached_type: None,
        };
        current.merge_sparse(RateLimitSnapshot {
            primary: Some(RateLimitWindow {
                used_percent: 3.0,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(current.primary.unwrap().used_percent, 3.0);
        assert_eq!(current.secondary.unwrap().used_percent, 2.0);
    }
}
