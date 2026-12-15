//! Platforms are keyed by target triple, which the retired
//! Tauri build (0.5.19 and older), polling the same URL for `darwin-aarch64`,
//! never finds: the native app cannot open its library.
//!
//! `notes` is the newest release's lines as one string, for installs from before
//! `changes`. `scripts/release/manifest.py` writes `changes` and `notes`.

use std::collections::HashMap;

use serde::Deserialize;

use crate::Channel;

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    /// Both feeds distribute the same binary for a given build number.
    #[serde(default)]
    pub shared: bool,
    pub build_number: Option<u64>,
    pub version: String,
    #[serde(default)]
    pub changes: Vec<Change>,
    #[serde(default)]
    pub commit: Option<String>,
    pub platforms: HashMap<String, Asset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Change {
    pub version: String,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub lines: Vec<String>,
}

impl Change {
    pub fn label(&self) -> &str {
        let version = self.version.trim_start_matches('v');
        version.split_once('+').map_or(version, |(base, _)| base)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Asset {
    pub url: String,
    pub signature: String,
}

#[derive(Debug, Clone)]
pub struct Current {
    pub build_number: Option<u64>,
    pub channel: Channel,
    pub version: String,
    pub commit: Option<String>,
}

impl Manifest {
    pub fn parse(json: &str) -> Result<Self, String> {
        serde_json::from_str(json).map_err(|error| format!("unreadable release manifest: {error}"))
    }

    pub fn asset(&self, platform: &str) -> Option<&Asset> {
        self.platforms.get(platform)
    }

    /// Both channels follow main's first-parent history. A rerun or stale
    /// manifest cannot move an install backwards, even within one nightly date.
    pub fn offers(&self, channel: Channel, current: &Current) -> Result<bool, String> {
        if channel == Channel::Dev || current.channel == Channel::Dev {
            return Ok(false);
        }
        let published = parse_version(&self.version)?;
        let running = parse_version(&current.version)?;
        let base = |v: &semver::Version| (v.major, v.minor, v.patch);
        if base(&published) < base(&running) {
            return Ok(false);
        }
        if !self.shared
            && channel == Channel::Stable
            && current.channel == Channel::Stable
            && published <= running
        {
            return Ok(false);
        }
        let (Some(next), Some(installed)) = (self.build_number, current.build_number) else {
            // Old manifests and locally built binaries have no reliable order.
            return Ok(false);
        };
        Ok(next > installed
            || (!self.shared
                && next == installed
                && channel != current.channel
                && self.commit.is_some()
                && self.commit == current.commit))
    }
}

impl Manifest {
    /// Across a channel switch there is no "since": a stable version and a
    /// nightly commit do not order against each other.
    pub fn changes_since(&self, channel: Channel, current: &Current) -> Vec<Change> {
        let newer: Vec<&Change> = match channel {
            _ if current.channel == Channel::Dev => Vec::new(),
            Channel::Dev => Vec::new(),
            _ if !self.shared && channel != current.channel => {
                self.own_change().into_iter().collect()
            }
            Channel::Nightly => self
                .changes
                .iter()
                .take_while(|change| current.commit.is_none() || change.commit != current.commit)
                .collect(),
            Channel::Stable => {
                let Ok(running) = parse_version(&current.version) else {
                    return Vec::new();
                };
                self.changes
                    .iter()
                    .filter(|change| {
                        parse_version(&change.version).is_ok_and(|version| {
                            version > running
                                || (self.shared
                                    && version == running
                                    && change.commit != current.commit)
                        })
                    })
                    .collect()
            }
        };
        let mut seen: Vec<&str> = Vec::new();
        let mut releases = Vec::new();
        for change in newer {
            let mut lines = Vec::new();
            for line in &change.lines {
                let line = line.trim();
                if !line.is_empty() && !seen.contains(&line) {
                    seen.push(line);
                    lines.push(line.to_string());
                }
            }
            if !lines.is_empty() {
                releases.push(Change {
                    version: change.version.clone(),
                    commit: change.commit.clone(),
                    lines,
                });
            }
        }
        releases
    }
}

impl Manifest {
    fn own_change(&self) -> Option<&Change> {
        self.changes
            .iter()
            .find(|change| match (&change.commit, &self.commit) {
                (Some(entry), Some(release)) => entry == release,
                _ => change.version == self.version,
            })
    }
}

fn parse_version(text: &str) -> Result<semver::Version, String> {
    semver::Version::parse(text.trim_start_matches('v'))
        .map_err(|error| format!("`{text}` is not a version: {error}"))
}

pub fn platform() -> Option<&'static str> {
    platform_key(std::env::consts::OS, std::env::consts::ARCH)
}

fn platform_key(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"{
        "build_number": 20,
        "version": "0.6.0",
        "notes": "Native app.",
        "pub_date": "2026-10-23T12:00:00Z",
        "commit": "bbbb",
        "platforms": {
            "aarch64-apple-darwin": { "url": "https://example.com/Luma-aarch64.app.tar.gz", "signature": "c2ln" },
            "x86_64-unknown-linux-gnu": { "url": "https://example.com/luma-linux-x86_64.tar.gz", "signature": "c2ln" }
        }
    }"#;

    fn current(channel: Channel, version: &str, commit: Option<&str>) -> Current {
        Current {
            build_number: Some(19),
            channel,
            version: version.into(),
            commit: commit.map(Into::into),
        }
    }

    #[test]
    fn shared_archives_follow_build_order_even_within_one_version() {
        let mut manifest = Manifest::parse(MANIFEST).unwrap();
        manifest.shared = true;
        for feed in [Channel::Stable, Channel::Nightly] {
            let mut installed = current(Channel::Stable, "0.6.0", Some("aaaa"));
            assert!(manifest.offers(feed, &installed).unwrap());
            installed.build_number = Some(20);
            installed.commit = manifest.commit.clone();
            assert!(!manifest.offers(feed, &installed).unwrap());
            installed.version = "0.7.0".into();
            installed.build_number = Some(19);
            assert!(!manifest.offers(feed, &installed).unwrap());
        }
    }

    #[test]
    fn shared_builds_show_changes_since_the_installed_commit() {
        let mut manifest = with_changes();
        manifest.shared = true;
        let installed = current(Channel::Stable, "0.8.0", Some("c6"));
        assert_eq!(
            manifest.changes_since(Channel::Nightly, &installed).len(),
            2
        );
        assert_eq!(
            manifest.changes_since(Channel::Stable, &installed),
            manifest.changes[..1]
        );
    }

    #[test]
    fn reads_a_manifest() {
        let manifest = Manifest::parse(MANIFEST).unwrap();
        assert_eq!(manifest.version, "0.6.0");
        assert_eq!(
            manifest.asset("x86_64-unknown-linux-gnu").unwrap().url,
            "https://example.com/luma-linux-x86_64.tar.gz"
        );
        assert!(manifest.asset("x86_64-pc-windows-msvc").is_none());
    }

    #[test]
    fn a_manifest_without_platforms_is_refused() {
        assert!(Manifest::parse(r#"{"version":"0.6.0"}"#).is_err());
    }

    #[test]
    fn stable_moves_only_forward_by_version() {
        let manifest = Manifest::parse(MANIFEST).unwrap();
        let newer = |version| {
            manifest
                .offers(Channel::Stable, &current(Channel::Stable, version, None))
                .unwrap()
        };
        assert!(newer("0.5.19"));
        assert!(newer("0.6.0-rc.1"));
        assert!(!newer("0.6.0"));
        assert!(!newer("0.6.1"));
        assert!(!newer("1.0.0"));
    }

    #[test]
    fn stable_tolerates_a_tag_spelling() {
        let mut manifest = Manifest::parse(MANIFEST).unwrap();
        manifest.version = "v0.6.0".into();
        assert!(
            manifest
                .offers(Channel::Stable, &current(Channel::Stable, "0.5.19", None))
                .unwrap()
        );
    }

    #[test]
    fn stable_refuses_a_version_it_cannot_read() {
        let mut manifest = Manifest::parse(MANIFEST).unwrap();
        manifest.version = "latest".into();
        assert!(
            manifest
                .offers(Channel::Stable, &current(Channel::Stable, "0.5.19", None))
                .is_err()
        );
    }

    #[test]
    fn nightly_uses_source_order_even_on_the_same_day() {
        let mut manifest = Manifest::parse(MANIFEST).unwrap();
        manifest.version = "0.6.0-nightly.20261214+bbbb".into();
        let running = current(Channel::Nightly, "0.6.0", Some("aaaa"));
        assert!(manifest.offers(Channel::Nightly, &running).unwrap());
        for number in [None, Some(18), Some(19)] {
            manifest.build_number = number;
            assert!(!manifest.offers(Channel::Nightly, &running).unwrap());
        }
    }

    /// What every release before `changes` published: `notes` a URL.
    #[test]
    fn a_manifest_from_before_changes_still_reads() {
        let manifest = Manifest::parse(
            r#"{
                "version": "0.6.2",
                "notes": "https://github.com/lumashow/luma/releases/tag/v0.6.2",
                "pub_date": "2026-11-01T12:00:00Z",
                "commit": "bbbb",
                "platforms": { "aarch64-apple-darwin": { "url": "https://example.com/a", "signature": "c2ln" } }
            }"#,
        )
        .unwrap();
        assert!(manifest.changes.is_empty());
        assert!(
            manifest
                .changes_since(Channel::Stable, &current(Channel::Stable, "0.6.0", None))
                .is_empty()
        );
    }

    fn with_changes() -> Manifest {
        Manifest::parse(
            r#"{
                "version": "0.8.0",
                "notes": "- Clearer sync status",
                "commit": "c8",
                "changes": [
                    { "version": "0.8.0", "commit": "c8", "lines": ["Clearer sync status"] },
                    { "version": "0.7.0", "commit": "c7", "lines": ["Right-click a score to rename it", "New Low quality for laptops"] },
                    { "version": "0.6.0", "commit": "c6", "lines": ["New Low quality for laptops"] }
                ],
                "platforms": {}
            }"#,
        )
        .unwrap()
    }

    fn grouped(releases: Vec<Change>) -> Vec<(String, Vec<String>)> {
        releases
            .into_iter()
            .map(|change| (change.label().to_string(), change.lines))
            .collect()
    }

    fn group(label: &str, lines: &[&str]) -> (String, Vec<String>) {
        (
            label.into(),
            lines.iter().map(|line| line.to_string()).collect(),
        )
    }

    #[test]
    fn stable_shows_every_release_it_skipped() {
        let manifest = with_changes();
        let since = |version| {
            grouped(
                manifest.changes_since(Channel::Stable, &current(Channel::Stable, version, None)),
            )
        };
        assert_eq!(
            since("0.5.0"),
            [
                group("0.8.0", &["Clearer sync status"]),
                group(
                    "0.7.0",
                    &[
                        "Right-click a score to rename it",
                        "New Low quality for laptops"
                    ]
                ),
            ]
        );
        assert_eq!(
            since("0.7.0"),
            [group("0.8.0", &["Clearer sync status"])],
            "nothing it already runs"
        );
        assert!(since("0.8.0").is_empty());
    }

    #[test]
    fn nightly_shows_the_releases_above_its_commit() {
        let manifest = with_changes();
        let since = |commit| {
            grouped(manifest.changes_since(
                Channel::Nightly,
                &current(Channel::Nightly, "0.0.0", commit),
            ))
        };
        assert_eq!(
            since(Some("c7")),
            [group("0.8.0", &["Clearer sync status"])]
        );
        assert!(since(Some("c8")).is_empty());
        assert_eq!(since(Some("c1")).len(), 2);
    }

    #[test]
    fn a_nightly_label_drops_the_commit() {
        let change = |version: &str| Change {
            version: version.into(),
            commit: None,
            lines: Vec::new(),
        };
        assert_eq!(
            change("0.6.3-nightly.20261108+abc1234").label(),
            "0.6.3-nightly.20261108"
        );
        assert_eq!(change("v0.6.3").label(), "0.6.3");
    }

    #[test]
    fn dev_gains_no_changes() {
        assert!(
            with_changes()
                .changes_since(Channel::Dev, &current(Channel::Dev, "0.0.1", None))
                .is_empty()
        );
    }

    #[test]
    fn switching_channels_waits_for_the_target_to_catch_up() {
        for (from, to) in [
            (Channel::Nightly, Channel::Stable),
            (Channel::Stable, Channel::Nightly),
        ] {
            let mut manifest = Manifest::parse(MANIFEST).unwrap();
            let mut running = current(from, "0.6.0", Some("aaaa"));
            for number in [None, Some(18), Some(19)] {
                manifest.build_number = number;
                assert!(!manifest.offers(to, &running).unwrap());
            }
            manifest.commit = running.commit.clone();
            assert!(
                manifest.offers(to, &running).unwrap(),
                "same source on another channel"
            );
            manifest.commit = Some("bbbb".into());
            manifest.build_number = Some(20);
            assert!(manifest.offers(to, &running).unwrap());
            running.version = "0.7.0".into();
            assert!(
                !manifest.offers(to, &running).unwrap(),
                "lower release version"
            );
            running.version = "0.5.0".into();
            running.build_number = None;
            assert!(
                !manifest.offers(to, &running).unwrap(),
                "unknown installed order"
            );
        }
    }

    #[test]
    fn a_dev_build_is_offered_no_channel() {
        let manifest = Manifest::parse(MANIFEST).unwrap();
        for channel in [Channel::Stable, Channel::Nightly] {
            assert!(
                !manifest
                    .offers(channel, &current(Channel::Dev, "0.0.1", Some("aaaa")))
                    .unwrap()
            );
        }
    }

    #[test]
    fn a_channel_switch_shows_the_releases_own_lines() {
        let manifest = with_changes();
        let switched = manifest.changes_since(
            Channel::Stable,
            &current(Channel::Nightly, "0.9.0", Some("n1")),
        );
        assert_eq!(
            grouped(switched),
            [group("0.8.0", &["Clearer sync status"])]
        );
        let switched =
            manifest.changes_since(Channel::Nightly, &current(Channel::Stable, "0.5.0", None));
        assert_eq!(
            grouped(switched),
            [group("0.8.0", &["Clearer sync status"])]
        );
    }

    #[test]
    fn platform_keys_are_target_triples() {
        assert_eq!(
            platform_key("macos", "aarch64"),
            Some("aarch64-apple-darwin")
        );
        assert_eq!(
            platform_key("linux", "x86_64"),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(platform_key("freebsd", "x86_64"), None);
    }
}
