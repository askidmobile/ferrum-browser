//! Advanced tab management metadata: named & colored collapsible tab groups
//! and persistent tab session snapshots (`session.tsv`).

use std::fmt::Write as _;

/// Preset palette for named collapsible tab groups (distinct in dark and light themes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabGroupColor {
    Grey,
    #[default]
    Blue,
    Red,
    Yellow,
    Green,
    Pink,
    Purple,
    Cyan,
    Orange,
}

impl TabGroupColor {
    pub const ALL: [Self; 9] = [
        Self::Grey,
        Self::Blue,
        Self::Red,
        Self::Yellow,
        Self::Green,
        Self::Pink,
        Self::Purple,
        Self::Cyan,
        Self::Orange,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grey => "grey",
            Self::Blue => "blue",
            Self::Red => "red",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Pink => "pink",
            Self::Purple => "purple",
            Self::Cyan => "cyan",
            Self::Orange => "orange",
        }
    }

    pub fn from_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "grey" | "gray" => Self::Grey,
            "red" => Self::Red,
            "yellow" => Self::Yellow,
            "green" => Self::Green,
            "pink" => Self::Pink,
            "purple" => Self::Purple,
            "cyan" => Self::Cyan,
            "orange" => Self::Orange,
            _ => Self::Blue,
        }
    }

    pub const fn rgba(self, dark: bool) -> [u8; 4] {
        match (self, dark) {
            (Self::Grey, true) => [154, 160, 166, 255],
            (Self::Grey, false) => [95, 99, 104, 255],
            (Self::Blue, true) => [102, 157, 246, 255],
            (Self::Blue, false) => [26, 115, 232, 255],
            (Self::Red, true) => [242, 139, 130, 255],
            (Self::Red, false) => [217, 48, 37, 255],
            (Self::Yellow, true) => [253, 214, 99, 255],
            (Self::Yellow, false) => [242, 153, 0, 255],
            (Self::Green, true) => [129, 201, 149, 255],
            (Self::Green, false) => [24, 128, 56, 255],
            (Self::Pink, true) => [255, 139, 203, 255],
            (Self::Pink, false) => [208, 24, 132, 255],
            (Self::Purple, true) => [197, 138, 249, 255],
            (Self::Purple, false) => [147, 52, 230, 255],
            (Self::Cyan, true) => [120, 217, 236, 255],
            (Self::Cyan, false) => [0, 123, 131, 255],
            (Self::Orange, true) => [252, 173, 112, 255],
            (Self::Orange, false) => [232, 113, 10, 255],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabGroup {
    pub id: u64,
    pub title: String,
    pub color: TabGroupColor,
    pub collapsed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub muted: bool,
    pub group_id: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub tabs: Vec<SavedTab>,
    pub active_index: usize,
    pub groups: Vec<TabGroup>,
}

impl SessionSnapshot {
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "ACTIVE\t{}", self.active_index);
        for g in &self.groups {
            let title = sanitize_field(&g.title);
            let _ = writeln!(
                out,
                "GROUP\t{}\t{}\t{}\t{}",
                g.id,
                title,
                g.color.as_str(),
                g.collapsed
            );
        }
        for t in &self.tabs {
            let url = sanitize_field(&t.url);
            let title = sanitize_field(&t.title);
            let gid = t.group_id.map(|v| v.to_string()).unwrap_or_default();
            let _ = writeln!(
                out,
                "TAB\t{url}\t{title}\t{}\t{}\t{gid}",
                t.pinned, t.muted
            );
        }
        out
    }

    pub fn deserialize(raw: &str) -> Self {
        let mut snap = Self::default();
        for line in raw.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            match parts.first().copied() {
                Some("ACTIVE") if parts.len() >= 2 => {
                    snap.active_index = parts[1].parse().unwrap_or(0);
                }
                Some("GROUP") if parts.len() >= 5 => {
                    if let Ok(id) = parts[1].parse::<u64>() {
                        snap.groups.push(TabGroup {
                            id,
                            title: parts[2].to_owned(),
                            color: TabGroupColor::from_str(parts[3]),
                            collapsed: parts[4] == "true",
                        });
                    }
                }
                Some("TAB") if parts.len() >= 6 => {
                    let url = parts[1];
                    if crate::storage::links::native_destination(url).is_some() {
                        snap.tabs.push(SavedTab {
                            url: url.to_owned(),
                            title: parts[2].to_owned(),
                            pinned: parts[3] == "true",
                            muted: parts[4] == "true",
                            group_id: if parts[5].is_empty() {
                                None
                            } else {
                                parts[5].parse::<u64>().ok()
                            },
                        });
                    }
                }
                _ => {}
            }
        }
        if !snap.tabs.is_empty() {
            snap.active_index = snap.active_index.min(snap.tabs.len() - 1);
        } else {
            snap.active_index = 0;
        }
        snap
    }
}

fn sanitize_field(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_snapshot_round_trips_groups_pin_mute_and_filters_unsafe_urls() {
        let snap = SessionSnapshot {
            active_index: 1,
            groups: vec![TabGroup {
                id: 7,
                title: String::from("Research"),
                color: TabGroupColor::Purple,
                collapsed: true,
            }],
            tabs: vec![
                SavedTab {
                    url: String::from("https://example.com/"),
                    title: String::from("Example"),
                    pinned: true,
                    muted: false,
                    group_id: None,
                },
                SavedTab {
                    url: String::from("https://rust-lang.org/"),
                    title: String::from("Rust"),
                    pinned: false,
                    muted: true,
                    group_id: Some(7),
                },
                SavedTab {
                    url: String::from("javascript:alert(1)"),
                    title: String::from("Bad"),
                    pinned: false,
                    muted: false,
                    group_id: None,
                },
            ],
        };
        let encoded = snap.serialize();
        let decoded = SessionSnapshot::deserialize(&encoded);
        assert_eq!(decoded.groups, snap.groups);
        assert_eq!(decoded.tabs.len(), 2);
        assert!(decoded.tabs[0].pinned);
        assert!(decoded.tabs[1].muted);
        assert_eq!(decoded.tabs[1].group_id, Some(7));
        assert_eq!(decoded.active_index, 1);
    }
}
