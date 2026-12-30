//! Plans: the reviewable list of actions `wupdedup plan` writes and
//! `wupdedup apply` executes (plan 002 D3).
//!
//! A plan is deterministic JSON: the same index (and the same strategy)
//! gives a byte-identical file. It holds one group per set of duplicates
//! with the evidence they were grouped on (size + digest), the file to keep,
//! and one action per other copy. Each action carries the evidence it relies
//! on (size, digests and mtime as indexed) and a stable id derived from its
//! content. The `review` section lists findings for a human (similar but
//! not identical files: same-moment groups (P12) and similar-image groups
//! by perceptual hash (P13)); `apply` never executes it.
//!
//! The plan id is the BLAKE3 hash of the plan file's bytes: editing a plan
//! (removing an action, choosing another file to keep) makes a new plan.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

use crate::db::{DB, FileRow, path_bytes};
use crate::dedupe::DedupeStrategy;
use crate::storage::archive::is_member_key;
use crate::storage::hash::to_hex;
use crate::storage::local::HASH_ALGO;

pub mod apply;

/// `format` of every plan file.
pub const FORMAT: &str = "wupdedup-plan";
/// `version` of the plan layout this wupdedup writes and reads.
pub const VERSION: u32 = 1;

/// Source kinds a plan can act on.
pub const KIND_LOCAL: &str = "local";
pub const KIND_RCLONE: &str = "rclone";
/// Zip archives (local or through rclone): never acted on. A plan has no
/// group of this kind; `parse` refuses one.
pub const KIND_ARCHIVE: &str = crate::storage::archive::KIND;

/// A file path or remote key. Serialized as a string when it is UTF-8,
/// else as `{"hex": "..."}` of the raw bytes, so no path is lost.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(pub Vec<u8>);

impl Key {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The key as text (lossy for non-UTF-8 paths), for display.
    pub fn display(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }

    /// The key as a local path.
    pub fn path_buf(&self) -> PathBuf {
        FileRow::new(self.0.clone(), 0).path_buf()
    }
}

impl From<&Path> for Key {
    fn from(path: &Path) -> Self {
        Key(path_bytes(path))
    }
}

impl Serialize for Key {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match std::str::from_utf8(&self.0) {
            Ok(text) => s.serialize_str(text),
            Err(_) => {
                #[derive(Serialize)]
                struct Hex {
                    hex: String,
                }
                Hex {
                    hex: to_hex(&self.0),
                }
                .serialize(s)
            }
        }
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Text(String),
            Hex { hex: String },
        }
        match Repr::deserialize(d)? {
            Repr::Text(text) => Ok(Key(text.into_bytes())),
            Repr::Hex { hex } => from_hex(&hex)
                .map(Key)
                .ok_or_else(|| serde::de::Error::custom(format!("invalid hex path {hex:?}"))),
        }
    }
}

fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

/// A file as the index recorded it: the evidence an action relies on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEvidence {
    pub path: Key,
    pub size: u64,
    /// Modification time as indexed, in nanoseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_ns: Option<i64>,
    /// Every digest the index has for the file, by algorithm.
    pub hashes: BTreeMap<String, String>,
}

impl FileEvidence {
    pub fn from_row(row: &FileRow) -> Self {
        Self {
            path: Key(row.path.clone()),
            size: row.size,
            mtime_ns: row.mtime_ns,
            hashes: row.hashes.iter().cloned().collect(),
        }
    }
}

/// What to do with a duplicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    /// Remove the duplicate.
    Delete,
    /// Move the duplicate to `to` (never over an existing file).
    Move,
    /// Move the duplicate to `to`, a path that mirrors its original one.
    Archive,
    /// Replace the duplicate with a symlink to the kept file (local only).
    Symlink,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Delete => "delete",
            Op::Move => "move",
            Op::Archive => "archive",
            Op::Symlink => "symlink",
        }
    }

    /// Whether the op needs a `to`.
    pub fn has_target(self) -> bool {
        matches!(self, Op::Move | Op::Archive)
    }
}

/// One change to one duplicate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    /// Stable id: a hash of the action's content ([`action_id`]). `apply`
    /// recomputes it, so a hand-edited action needs no id update.
    pub id: String,
    pub op: Op,
    /// Target of a move or archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Key>,
    /// The duplicate, as indexed.
    pub file: FileEvidence,
}

/// Files of one source with the same content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// Bucket name in the index (`local`, an `[[rclone]]` name).
    pub source: String,
    /// Source kind: `local` or `rclone`.
    pub kind: String,
    /// Content evidence the group rests on: size, algorithm and digest.
    pub size: u64,
    pub algo: String,
    pub digest: String,
    /// The copy that stays.
    pub keep: FileEvidence,
    pub actions: Vec<Action>,
}

/// A finding for a human: never executed by `apply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewItem {
    /// Stable id of the finding (for `same-moment`: a hash of the moment
    /// and camera, [`crate::similarity::MomentKey::id`]; for
    /// `similar-image`: a hash of the group's content digests,
    /// [`crate::similarity::images::group_id`]). Optional in files written
    /// by hand.
    #[serde(default)]
    pub id: String,
    /// What kind of finding (`same-moment`, `similar-image`, ...).
    pub kind: String,
    /// Why the files are listed.
    pub reason: String,
    pub files: Vec<ReviewFile>,
    /// Extra evidence (distances, EXIF fields, ...).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub evidence: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFile {
    pub source: String,
    pub file: FileEvidence,
}

/// A plan file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    /// Always [`FORMAT`].
    pub format: String,
    /// Plan layout version ([`VERSION`]).
    pub version: u32,
    /// The strategy the plan was made with (informational).
    pub strategy: String,
    pub groups: Vec<Group>,
    /// Never executed by `apply`.
    #[serde(default)]
    pub review: Vec<ReviewItem>,
}

/// The content an action id is computed from.
#[derive(Serialize)]
struct IdInput<'a> {
    source: &'a str,
    kind: &'a str,
    op: Op,
    to: Option<&'a Key>,
    file: &'a FileEvidence,
    keep: &'a FileEvidence,
}

/// Stable id of `action` in `group`: the first 32 hex digits of the BLAKE3
/// hash of its content (source, op, target, the duplicate's and the kept
/// file's evidence). Independent of the order groups or actions appear in.
pub fn action_id(group: &Group, op: Op, to: Option<&Key>, file: &FileEvidence) -> String {
    let input = IdInput {
        source: &group.source,
        kind: &group.kind,
        op,
        to,
        file,
        keep: &group.keep,
    };
    let bytes = serde_json::to_vec(&input).expect("plan evidence serializes");
    blake3::hash(&bytes).to_hex()[..32].to_string()
}

/// Plan id: BLAKE3 of the plan file's bytes, in hex.
pub fn plan_id(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

impl Plan {
    /// An empty plan for `strategy`.
    pub fn new(strategy: &DedupeStrategy) -> Self {
        Self {
            format: FORMAT.to_string(),
            version: VERSION,
            strategy: strategy_name(strategy).to_string(),
            groups: Vec::new(),
            review: Vec::new(),
        }
    }

    /// The plan file: pretty JSON with a final newline. Deterministic:
    /// struct fields in declaration order, digests in a sorted map.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Parse and check a plan file. Ids are recomputed from the actions'
    /// content (an edited action keeps working); the result is refused when
    /// two actions are the same action or an action is malformed.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut plan: Plan = serde_json::from_slice(bytes).context("Not a valid plan file")?;
        if plan.format != FORMAT {
            bail!(
                "Not a wupdedup plan (format {:?}, expected {FORMAT:?})",
                plan.format
            );
        }
        if plan.version != VERSION {
            bail!(
                "Plan version {} is not supported (this wupdedup reads version {VERSION})",
                plan.version
            );
        }
        let mut seen = HashSet::new();
        let mut recomputed = 0usize;
        for group in &mut plan.groups {
            if group.kind != KIND_LOCAL && group.kind != KIND_RCLONE {
                bail!(
                    "Group of source '{}' has kind {:?}: only local and rclone sources can be acted on",
                    group.source,
                    group.kind
                );
            }
            if let Some(member) = std::iter::once(&group.keep.path)
                .chain(group.actions.iter().map(|a| &a.file.path))
                .chain(group.actions.iter().filter_map(|a| a.to.as_ref()))
                .find(|k| is_member_key(k.as_bytes()))
            {
                bail!(
                    "Group of source '{}' names {}, a file inside an archive: archives are \
                     read-only and their files are never acted on or kept by a plan",
                    group.source,
                    member.display()
                );
            }
            let keep = group.keep.path.clone();
            let mut ids = Vec::with_capacity(group.actions.len());
            for action in &group.actions {
                let what = format!("{} {}", action.op.as_str(), action.file.path.display());
                match (action.op.has_target(), &action.to) {
                    (true, None) => bail!("Action {what} has no \"to\""),
                    (false, Some(_)) => bail!("Action {what} must not have a \"to\""),
                    _ => {}
                }
                if action.op == Op::Symlink && group.kind != KIND_LOCAL {
                    bail!("Action {what}: symlink works on local sources only");
                }
                if action.file.path == keep {
                    bail!("Action {what} acts on the group's kept file");
                }
                let id = action_id(group, action.op, action.to.as_ref(), &action.file);
                if !seen.insert(id.clone()) {
                    bail!("Action {what} appears twice in the plan");
                }
                ids.push(id);
            }
            for (action, id) in group.actions.iter_mut().zip(ids) {
                if action.id != id {
                    recomputed += 1;
                    action.id = id;
                }
            }
        }
        if recomputed > 0 {
            debug!("{recomputed} edited action(s): ids recomputed from their content");
        }
        Ok(plan)
    }

    /// Number of actions over all groups.
    pub fn action_count(&self) -> usize {
        self.groups.iter().map(|g| g.actions.len()).sum()
    }
}

/// The strategy's name in a plan.
pub fn strategy_name(strategy: &DedupeStrategy) -> &'static str {
    match strategy {
        DedupeStrategy::Delete => "delete",
        DedupeStrategy::Move(_) => "move",
        DedupeStrategy::Symlink => "symlink",
        DedupeStrategy::Archive(_) => "archive",
    }
}

/// The op and target for one duplicate of a group under `strategy`, or
/// None when the strategy does not apply to the source kind (only delete
/// is planned for remote sources; edit the plan for a remote move).
fn op_for(strategy: &DedupeStrategy, kind: &str, file: &FileEvidence) -> Option<(Op, Option<Key>)> {
    if kind != KIND_LOCAL {
        return matches!(strategy, DedupeStrategy::Delete).then_some((Op::Delete, None));
    }
    let path = file.path.path_buf();
    Some(match strategy {
        DedupeStrategy::Delete => (Op::Delete, None),
        DedupeStrategy::Symlink => (Op::Symlink, None),
        DedupeStrategy::Move(dir) => {
            let name = path.file_name()?;
            (Op::Move, Some(Key::from(dir.join(name).as_path())))
        }
        DedupeStrategy::Archive(dir) => {
            let rel = path.strip_prefix("/").unwrap_or(&path);
            (Op::Archive, Some(Key::from(dir.join(rel).as_path())))
        }
    })
}

/// A group of `files` (sorted, at least two; the first is kept) with one
/// action per other file under `strategy`. Ids are not set yet.
pub fn group_with_actions(
    strategy: &DedupeStrategy,
    source: &str,
    kind: &str,
    algo: &str,
    digest: &str,
    files: Vec<FileEvidence>,
) -> Group {
    let mut files = files.into_iter();
    let keep = files.next().expect("a group has a kept file");
    let mut group = Group {
        source: source.to_string(),
        kind: kind.to_string(),
        size: keep.size,
        algo: algo.to_string(),
        digest: digest.to_string(),
        keep,
        actions: Vec::new(),
    };
    for file in files {
        if let Some((op, to)) = op_for(strategy, kind, &file) {
            group.actions.push(Action {
                id: String::new(),
                op,
                to,
                file,
            });
        }
    }
    group
}

/// Make move targets unique within the plan: when several actions would
/// move a file to the same path (same file name from different
/// directories), each of them gets `<stem>.<8 hex digits of its source
/// path's hash>.<ext>`. Deterministic and independent of order.
fn disambiguate_targets(groups: &mut [Group]) {
    let mut count: HashMap<Key, usize> = HashMap::new();
    for action in groups.iter().flat_map(|g| &g.actions) {
        if let Some(to) = &action.to {
            *count.entry(to.clone()).or_default() += 1;
        }
    }
    for group in groups.iter_mut() {
        for action in &mut group.actions {
            let Some(to) = &action.to else { continue };
            if count[to] < 2 {
                continue;
            }
            let target = to.path_buf();
            let tag = &blake3::hash(action.file.path.as_bytes()).to_hex()[..8];
            let stem = target.file_stem().unwrap_or_default().to_string_lossy();
            let name = match target.extension() {
                Some(ext) => format!("{stem}.{tag}.{}", ext.to_string_lossy()),
                None => format!("{stem}.{tag}"),
            };
            action.to = Some(Key::from(target.with_file_name(name).as_path()));
        }
    }
}

/// Set every action's id from its content.
pub fn assign_ids(groups: &mut [Group]) {
    for group in groups.iter_mut() {
        let ids: Vec<String> = group
            .actions
            .iter()
            .map(|a| action_id(group, a.op, a.to.as_ref(), &a.file))
            .collect();
        for (action, id) in group.actions.iter_mut().zip(ids) {
            action.id = id;
        }
    }
}

/// Finish a list of groups: unique move targets, then ids.
pub fn finish_groups(groups: &mut [Group]) {
    disambiguate_targets(groups);
    assign_ids(groups);
}

/// The plan for every duplicate group of the index under `strategy`.
///
/// Reads the index only (never the disk), so the same index gives the same
/// plan. Sources of kind `local` and `rclone` are planned, in bucket name
/// order, groups in the index's order (algorithm, digest, size), files by
/// path; the first file of a group is kept. Archive sources (kind
/// `archive`) are never planned: their files are neither acted on nor kept,
/// and a duplicate of a local file inside an archive is reported by
/// `DB::cross_source_groups` only. Local rows without a BLAKE3
/// digest or mtime cannot be verified by `apply` and are left out. Move and
/// archive targets are made absolute here.
///
/// The `review` section gets the same-moment groups of every source
/// ([`crate::similarity`]): files captured at one moment by one camera with
/// different content, then the similar-image groups (perceptual hashes
/// within the default threshold). They are never actions.
pub fn build_plan(db: &DB, strategy: &DedupeStrategy) -> Result<Plan> {
    build_plan_with(db, strategy, &ReviewOptions::default())
}

/// Settings of the plan's `review` section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReviewOptions {
    /// Hamming threshold of similar-image groups (bits of 64).
    pub phash_threshold: u32,
}

impl Default for ReviewOptions {
    fn default() -> Self {
        Self {
            phash_threshold: crate::similarity::DEFAULT_PHASH_THRESHOLD,
        }
    }
}

impl From<&crate::config::SimilarityConfig> for ReviewOptions {
    fn from(c: &crate::config::SimilarityConfig) -> Self {
        Self {
            phash_threshold: c.phash_threshold,
        }
    }
}

/// [`build_plan`] with explicit review settings.
pub fn build_plan_with(db: &DB, strategy: &DedupeStrategy, review: &ReviewOptions) -> Result<Plan> {
    let strategy = match strategy {
        DedupeStrategy::Move(dir) => DedupeStrategy::Move(std::path::absolute(dir)?),
        DedupeStrategy::Archive(dir) => DedupeStrategy::Archive(std::path::absolute(dir)?),
        other => other.clone(),
    };
    let mut plan = Plan::new(&strategy);
    for name in db.source_names()? {
        let bucket = db.bucket(&name)?;
        let kind = bucket.kind()?.unwrap_or_default();
        if kind != KIND_LOCAL && kind != KIND_RCLONE {
            if kind == KIND_ARCHIVE {
                debug!("Not planning source '{name}': archives are read-only");
            } else {
                debug!("Not planning source '{name}' (kind {kind:?}): report only");
            }
            continue;
        }
        let mut remote_skipped = 0usize;
        for group in bucket.duplicate_groups()? {
            let files: Vec<FileEvidence> = group
                .files
                .iter()
                .filter(|row| {
                    if is_member_key(&row.path) {
                        warn!("Not planning '{}': it is inside an archive", row.key());
                        return false;
                    }
                    let usable = kind != KIND_LOCAL
                        || (row.hash(HASH_ALGO).is_some() && row.mtime_ns.is_some());
                    if !usable {
                        warn!(
                            "Not planning '{}': no {HASH_ALGO} digest or mtime",
                            row.key()
                        );
                    }
                    usable
                })
                .map(FileEvidence::from_row)
                .collect();
            if files.len() < 2 {
                continue;
            }
            let g = group_with_actions(&strategy, &name, &kind, &group.algo, &group.hash, files);
            if g.actions.is_empty() {
                remote_skipped += 1;
            }
            plan.groups.push(g);
        }
        if remote_skipped > 0 {
            warn!(
                "Source '{name}': {remote_skipped} group(s) without actions: only delete is \
                 planned for remote sources (edit the plan to move remote files)"
            );
        }
    }
    finish_groups(&mut plan.groups);
    plan.review = crate::similarity::same_moment_review(db)?;
    plan.review.extend(crate::similarity::similar_image_review(
        db,
        review.phash_threshold,
    )?);
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(path: &str, size: u64) -> FileEvidence {
        FileEvidence {
            path: Key(path.as_bytes().to_vec()),
            size,
            mtime_ns: Some(1),
            hashes: BTreeMap::from([("blake3".into(), "ab".into())]),
        }
    }

    fn plan_of(strategy: &DedupeStrategy, groups: Vec<Vec<FileEvidence>>) -> Plan {
        let mut plan = Plan::new(strategy);
        for files in groups {
            plan.groups.push(group_with_actions(
                strategy, "local", KIND_LOCAL, "blake3", "ab", files,
            ));
        }
        finish_groups(&mut plan.groups);
        plan
    }

    #[test]
    fn test_key_round_trips_utf8_and_raw_bytes() {
        for key in [Key(b"/a/b.jpg".to_vec()), Key(vec![b'/', 0xff, 0xfe, b'x'])] {
            let json = serde_json::to_string(&key).unwrap();
            assert_eq!(serde_json::from_str::<Key>(&json).unwrap(), key);
        }
        assert_eq!(
            serde_json::to_string(&Key(b"/a".to_vec())).unwrap(),
            "\"/a\""
        );
        assert_eq!(
            serde_json::to_string(&Key(vec![0xff])).unwrap(),
            "{\"hex\":\"ff\"}"
        );
        assert!(serde_json::from_str::<Key>("{\"hex\":\"f\"}").is_err());
    }

    #[test]
    fn test_ids_are_stable_and_order_independent() {
        let s = DedupeStrategy::Delete;
        let a = plan_of(
            &s,
            vec![
                vec![ev("/k", 1), ev("/x", 1)],
                vec![ev("/m", 2), ev("/y", 2)],
            ],
        );
        let b = plan_of(
            &s,
            vec![
                vec![ev("/m", 2), ev("/y", 2)],
                vec![ev("/k", 1), ev("/x", 1)],
            ],
        );
        assert_eq!(a.groups[0].actions[0].id, b.groups[1].actions[0].id);
        assert_eq!(a.groups[0].actions[0].id.len(), 32);
        assert_ne!(a.groups[0].actions[0].id, a.groups[1].actions[0].id);
        // The kept file is part of the action's meaning.
        let c = plan_of(&s, vec![vec![ev("/j", 1), ev("/x", 1)]]);
        assert_ne!(a.groups[0].actions[0].id, c.groups[0].actions[0].id);
    }

    #[test]
    fn test_parse_recomputes_ids_and_refuses_bad_actions() {
        let s = DedupeStrategy::Delete;
        let mut plan = plan_of(&s, vec![vec![ev("/k", 1), ev("/x", 1), ev("/z", 1)]]);
        let id = plan.groups[0].actions[0].id.clone();
        plan.groups[0].actions[0].id = "edited".into();
        let parsed = Plan::parse(&plan.to_bytes().unwrap()).unwrap();
        assert_eq!(parsed.groups[0].actions[0].id, id);

        let mut dup = plan.clone();
        let again = dup.groups[0].actions[0].clone();
        dup.groups[0].actions.push(again);
        let err = Plan::parse(&dup.to_bytes().unwrap()).unwrap_err();
        assert!(err.to_string().contains("twice"), "{err}");

        let mut keep = plan.clone();
        keep.groups[0].actions[0].file = keep.groups[0].keep.clone();
        let err = Plan::parse(&keep.to_bytes().unwrap()).unwrap_err();
        assert!(err.to_string().contains("kept file"), "{err}");

        let mut no_to = plan.clone();
        no_to.groups[0].actions[0].op = Op::Move;
        assert!(Plan::parse(&no_to.to_bytes().unwrap()).is_err());

        let mut remote_link = plan.clone();
        remote_link.groups[0].kind = KIND_RCLONE.into();
        remote_link.groups[0].actions[0].op = Op::Symlink;
        assert!(Plan::parse(&remote_link.to_bytes().unwrap()).is_err());

        let mut archive = plan.clone();
        archive.groups[0].kind = KIND_ARCHIVE.into();
        let err = Plan::parse(&archive.to_bytes().unwrap()).unwrap_err();
        assert!(err.to_string().contains("only local and rclone"), "{err}");

        // A file inside an archive, under a kind that is otherwise acted on:
        // as the duplicate, as the kept file, as a move target.
        for key in [":archive:pics:t.zip/a.jpg", "/d/t.zip!/a.jpg"] {
            let mut member = plan.clone();
            member.groups[0].actions[0].file.path = Key(key.into());
            let err = Plan::parse(&member.to_bytes().unwrap()).unwrap_err();
            assert!(err.to_string().contains("inside an archive"), "{err}");
            let mut kept = plan.clone();
            kept.groups[0].keep.path = Key(key.into());
            assert!(Plan::parse(&kept.to_bytes().unwrap()).is_err());
            let mut target = plan.clone();
            target.groups[0].actions[0].op = Op::Move;
            target.groups[0].actions[0].to = Some(Key(key.into()));
            assert!(Plan::parse(&target.to_bytes().unwrap()).is_err());
        }

        let mut version = plan;
        version.version = 99;
        let err = Plan::parse(&version.to_bytes().unwrap()).unwrap_err();
        assert!(err.to_string().contains("version 99"), "{err}");
    }

    #[test]
    fn test_move_targets_are_made_unique() {
        let s = DedupeStrategy::Move(PathBuf::from("/dups"));
        let plan = plan_of(
            &s,
            vec![
                vec![ev("/a/keep.jpg", 1), ev("/b/IMG_1.jpg", 1)],
                vec![
                    ev("/c/keep2.jpg", 2),
                    ev("/d/IMG_1.jpg", 2),
                    ev("/e/other", 2),
                ],
            ],
        );
        let targets: Vec<String> = plan
            .groups
            .iter()
            .flat_map(|g| &g.actions)
            .map(|a| a.to.as_ref().unwrap().display())
            .collect();
        assert_eq!(targets.len(), 3);
        assert!(targets[0].starts_with("/dups/IMG_1.") && targets[0].ends_with(".jpg"));
        assert!(targets[1].starts_with("/dups/IMG_1.") && targets[1].ends_with(".jpg"));
        assert_ne!(targets[0], targets[1]);
        assert_eq!(targets[2], "/dups/other");
    }

    #[test]
    fn test_remote_groups_plan_delete_only() {
        let rows = vec![ev("pics:a", 1), ev("pics:b", 1)];
        let g = group_with_actions(
            &DedupeStrategy::Delete,
            "pics",
            KIND_RCLONE,
            "md5",
            "ab",
            rows.clone(),
        );
        assert_eq!(g.actions.len(), 1);
        assert_eq!(g.actions[0].op, Op::Delete);
        let g = group_with_actions(
            &DedupeStrategy::Symlink,
            "pics",
            KIND_RCLONE,
            "md5",
            "ab",
            rows,
        );
        assert!(g.actions.is_empty());
    }
}
