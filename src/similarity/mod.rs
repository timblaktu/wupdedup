//! Similar but not identical files, for review only (plan 002 D5): nothing
//! here ever becomes an action. Results go to the plan's `review` section,
//! which `apply` never reads.
//!
//! Stage 0, same moment (P12): files captured at the same moment by the
//! same camera but with different content, e.g. a photo and a re-encoded
//! copy that kept its EXIF (a resized export, a HEIC converted to JPEG with
//! its metadata, an edited copy).
//!
//! The rule is conservative, because a false group costs a human's time
//! and two burst frames shot within one second look like one moment when
//! only seconds are compared. Files are grouped by the key
//! `(media kind, capture time, camera make, model, serial)`, compared
//! exactly (missing fields must be missing on both), and a file takes part
//! only when its capture is precise enough to name one shot:
//! - images need the sub-seconds (`SubSecTimeOriginal`) AND at least one
//!   camera field (make, model or serial). Without sub-seconds, burst frames
//!   of one second would group; without a camera, two people's photos of
//!   the same instant would;
//! - videos (second precision only; containers have no sub-seconds) need a
//!   camera field: one camera cannot start two recordings in one second;
//! - an image and a video never group (different time scales: EXIF wall
//!   clock vs. container UTC instant);
//! - the group needs at least two different BLAKE3 digests (files without
//!   one are skipped). Copies with the same digest are exact duplicates,
//!   handled by the plan's groups; they are listed in a review group only
//!   next to a different content of the same moment.
//!
//! `OffsetTimeOriginal` is not part of the key (converters often drop it);
//! the offsets seen are listed in the evidence.
//!
//! Stage 1, similar images (P13): [`images`] groups contents whose 64-bit
//! perceptual hash ([`phash`]) lies within a Hamming threshold, with
//! czkawka's grouping ([`group`], [`bktree`]; MIT, see NOTICE). Its items
//! have kind [`KIND_SIMILAR_IMAGE`].

pub mod bktree;
#[doc(hidden)]
pub mod fixture;
pub mod group;
pub mod images;
pub mod phash;

pub use images::{
    DEFAULT_PHASH_THRESHOLD, KIND_SIMILAR_IMAGE, MAX_PHASH_THRESHOLD, PhashReport,
    hash_source_images, similar_image_review,
};

use anyhow::Result;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

use crate::db::{CapturedFile, DB};
use crate::media::{Capture, CaptureKind};
use crate::plan::{FileEvidence, ReviewFile, ReviewItem};

/// `kind` of a same-moment review item.
pub const KIND_SAME_MOMENT: &str = "same-moment";

/// The grouping key of a capture under the stage-0 rule, or None when the
/// capture is not precise enough to take part (see the module docs).
pub fn moment_key(c: &Capture) -> Option<MomentKey> {
    let eligible = match c.kind {
        CaptureKind::Image => c.subsec.is_some() && c.has_camera(),
        CaptureKind::Video => c.has_camera(),
    };
    eligible.then(|| MomentKey {
        kind: c.kind,
        moment: c.moment(),
        make: c.make.clone(),
        model: c.model.clone(),
        serial: c.serial.clone(),
    })
}

/// What files of one same-moment group share.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MomentKey {
    pub kind: CaptureKind,
    /// Capture time with sub-seconds when present ([`Capture::moment`]).
    pub moment: String,
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
}

impl MomentKey {
    /// Stable id of the group: the first 32 hex digits of the BLAKE3 hash
    /// of the key, so the same moment keeps its id across scans and plans
    /// whatever files join it.
    pub fn id(&self) -> String {
        let text = json!([
            KIND_SAME_MOMENT,
            self.kind.as_str(),
            self.moment,
            self.make,
            self.model,
            self.serial
        ])
        .to_string();
        blake3::hash(text.as_bytes()).to_hex()[..32].to_string()
    }

    fn camera(&self) -> String {
        let parts: Vec<&str> = [&self.make, &self.model, &self.serial]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        parts.join(" ")
    }
}

/// Group captured files by [`moment_key`]: groups with at least two
/// different BLAKE3 digests, in key order, files in input order.
pub fn group_captures(files: &[CapturedFile]) -> Vec<(MomentKey, Vec<&CapturedFile>)> {
    let mut groups: BTreeMap<MomentKey, Vec<&CapturedFile>> = BTreeMap::new();
    for f in files.iter().filter(|f| f.blake3.is_some()) {
        if let Some(key) = moment_key(&f.capture) {
            groups.entry(key).or_default().push(f);
        }
    }
    groups
        .into_iter()
        .filter(|(_, members)| {
            members
                .iter()
                .filter_map(|f| f.blake3.as_deref())
                .collect::<BTreeSet<_>>()
                .len()
                > 1
        })
        .collect()
}

/// Same-moment review items for every source of the index (archives
/// included: review items are never acted on). Deterministic: items in
/// key order, files by source and path.
pub fn same_moment_review(db: &DB) -> Result<Vec<ReviewItem>> {
    let captured = db.shared_time_captures()?;
    let mut items = Vec::new();
    for (key, members) in group_captures(&captured) {
        let ids: Vec<i64> = members.iter().map(|f| f.file_id).collect();
        let mut rows = db.rows_by_id(&ids)?;
        rows.sort_by(|a, b| (&a.source, &a.row.path).cmp(&(&b.source, &b.row.path)));
        let contents: BTreeSet<&str> = members.iter().filter_map(|f| f.blake3.as_deref()).collect();
        let offsets: BTreeSet<&str> = members
            .iter()
            .filter_map(|f| f.capture.offset.as_deref())
            .collect();
        let mut evidence = BTreeMap::new();
        evidence.insert("media".to_string(), json!(key.kind.as_str()));
        evidence.insert("capture_time".to_string(), json!(key.moment));
        for (name, value) in [
            ("make", &key.make),
            ("model", &key.model),
            ("serial", &key.serial),
        ] {
            if let Some(v) = value {
                evidence.insert(name.to_string(), json!(v));
            }
        }
        if !offsets.is_empty() {
            evidence.insert("utc_offsets".to_string(), json!(offsets));
        }
        evidence.insert("contents".to_string(), json!(contents.len()));
        items.push(ReviewItem {
            id: key.id(),
            kind: KIND_SAME_MOMENT.to_string(),
            reason: format!(
                "{} files with {} different contents captured at {} by {}",
                rows.len(),
                contents.len(),
                key.moment,
                key.camera()
            ),
            files: rows
                .iter()
                .map(|r| ReviewFile {
                    source: r.source.clone(),
                    file: FileEvidence::from_row(&r.row),
                })
                .collect(),
            evidence,
        });
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(time: &str, subsec: Option<&str>, model: Option<&str>) -> Capture {
        Capture {
            kind: CaptureKind::Image,
            time: time.into(),
            subsec: subsec.map(Into::into),
            offset: None,
            make: model.map(|_| "Canon".into()),
            model: model.map(Into::into),
            serial: None,
        }
    }

    fn file(id: i64, capture: Capture, blake3: Option<&str>) -> CapturedFile {
        CapturedFile {
            file_id: id,
            source: "local".into(),
            capture,
            blake3: blake3.map(Into::into),
        }
    }

    const T: &str = "2024-05-01T12:34:56";

    #[test]
    fn test_rule_needs_subseconds_and_a_camera_for_images() {
        assert!(moment_key(&image(T, Some("12"), Some("R6"))).is_some());
        // Burst risk: same second, no sub-seconds.
        assert!(moment_key(&image(T, None, Some("R6"))).is_none());
        // No camera identity.
        assert!(moment_key(&image(T, Some("12"), None)).is_none());
        let video = Capture {
            kind: CaptureKind::Video,
            time: "2024-05-01T10:34:56Z".into(),
            ..image(T, None, Some("iPhone 15"))
        };
        assert!(moment_key(&video).is_some());
        let anonymous_video = Capture {
            make: None,
            model: None,
            ..video
        };
        assert!(moment_key(&anonymous_video).is_none());
    }

    #[test]
    fn test_groups_need_two_contents_and_the_same_key() {
        let a = image(T, Some("12"), Some("R6"));
        let files = vec![
            file(1, a.clone(), Some("aa")),
            file(2, a.clone(), Some("bb")),
            // Same content as 1: listed, but not a new content.
            file(3, a.clone(), Some("aa")),
            // No digest: skipped.
            file(4, a.clone(), None),
            // Same second, other sub-seconds: another burst frame.
            file(5, image(T, Some("45"), Some("R6")), Some("cc")),
            // Other camera.
            file(6, image(T, Some("12"), Some("R5")), Some("dd")),
            // Identical content only: an exact duplicate, not for review.
            file(7, image(T, Some("99"), Some("R6")), Some("ee")),
            file(8, image(T, Some("99"), Some("R6")), Some("ee")),
            // Burst without sub-seconds: never grouped.
            file(9, image(T, None, Some("R6")), Some("ff")),
            file(10, image(T, None, Some("R6")), Some("gg")),
        ];
        let groups = group_captures(&files);
        assert_eq!(groups.len(), 1, "{groups:?}");
        let ids: Vec<i64> = groups[0].1.iter().map(|f| f.file_id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
        assert_eq!(groups[0].0.moment, "2024-05-01T12:34:56.12");
    }

    #[test]
    fn test_group_id_depends_on_the_key_only() {
        let k = moment_key(&image(T, Some("12"), Some("R6"))).unwrap();
        assert_eq!(k.id(), k.clone().id());
        assert_eq!(k.id().len(), 32);
        let other = moment_key(&image(T, Some("13"), Some("R6"))).unwrap();
        assert_ne!(k.id(), other.id());
    }
}
