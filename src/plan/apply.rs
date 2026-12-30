//! `apply`: execute a plan's actions after re-verifying each one.
//!
//! Policy:
//! - Every action passes the safety gate right before it runs (in report-only
//!   runs too, so the preview is honest). Local files: the kept file and the
//!   duplicate must still be regular files with the size, mtime and BLAKE3
//!   recorded in the plan, and two different files. Remote files: one rclone
//!   lookup of all kept files and duplicates of the remote; size and the
//!   provider digest must match the plan.
//! - A stale action (file changed, missing, or its kept file failed the
//!   gate) is refused and reported; the run continues with the next action.
//!   Actions on a remote that is not marked `read_write` are refused too.
//! - An action that fails while running is reported and counted; the run
//!   continues. The caller exits non-zero when any action failed.
//! - With a journal, each action is recorded as pending before it runs and
//!   as done/failed after; refusals are recorded too. Actions already done
//!   for the same plan id are skipped. A journal write error stops the run.
//! - `review` is never read.

use anyhow::Result;
use std::collections::{BTreeMap, HashMap, HashSet};
use tracing::{error, info, warn};

use super::{Action, FileEvidence, Group, KIND_LOCAL, KIND_RCLONE, Op, Plan};
use crate::config::RcloneConfig;
use crate::dedupe::{DedupeResult, check_pair, is_missing, replace_with_symlink, verify_unchanged};
use crate::journal::{self, Journal, Status};
use crate::storage::archive::is_member_key;
use crate::storage::local::{FileInfo, HASH_ALGO};
use crate::storage::rclone::{RcloneSource, Stat};
use crate::storage::{HashKind, Mutator, Source};

/// The rclone remotes `apply` may use, from the `[[rclone]]` configuration;
/// each one is started (rclone version check) on first use.
pub struct Remotes {
    configs: HashMap<String, RcloneConfig>,
    opened: HashMap<String, Result<RcloneSource, String>>,
}

impl Remotes {
    pub fn new(configs: &[RcloneConfig]) -> Self {
        Self {
            configs: configs
                .iter()
                .map(|c| (c.name.clone(), c.clone()))
                .collect(),
            opened: HashMap::new(),
        }
    }

    /// No remotes: every remote action is refused.
    pub fn none() -> Self {
        Self::new(&[])
    }

    /// The read-write source for bucket `name`, or why it cannot be changed.
    fn get(&mut self, name: &str) -> Result<&RcloneSource, String> {
        if !self.opened.contains_key(name) {
            let opened = match self.configs.get(name) {
                None => Err(format!(
                    "no [[rclone]] remote named '{name}' in the configuration"
                )),
                Some(c) if !c.read_write => Err(format!(
                    "remote '{name}' is read-only (set read_write = true in its [[rclone]] table \
                     to allow changes)"
                )),
                Some(c) => RcloneSource::from_config(c)
                    .map_err(|e| format!("cannot use rclone remote '{name}': {e:#}")),
            };
            self.opened.insert(name.to_string(), opened);
        }
        self.opened[name].as_ref().map_err(Clone::clone)
    }
}

/// Executes plans.
pub struct Applier<'a> {
    execute: bool,
    journal: Option<Journal>,
    local: &'a dyn Mutator,
    remotes: Remotes,
}

/// The journal entry of an action.
fn entry(group: &Group, action: &Action) -> journal::Entry {
    journal::Entry {
        action_id: action.id.clone(),
        source: group.source.clone(),
        op: action.op.as_str().to_string(),
        path: action.file.path.0.clone(),
        dest: action.to.as_ref().map(|k| k.0.clone()),
    }
}

/// The local scan record the gate compares against the disk.
fn local_record(file: &FileEvidence) -> std::result::Result<FileInfo, String> {
    let hash = file
        .hashes
        .get(HASH_ALGO)
        .ok_or_else(|| format!("the plan has no {HASH_ALGO} digest for it"))?;
    let mtime_ns = file
        .mtime_ns
        .ok_or_else(|| "the plan has no mtime for it".to_string())?;
    Ok(FileInfo {
        path: file.path.path_buf(),
        size: file.size,
        file_type: String::new(),
        hash: hash.clone(),
        modified: jiff::Timestamp::from_nanosecond(i128::from(mtime_ns))
            .map_err(|e| format!("bad mtime in the plan: {e}"))?,
    })
}

/// Gate for one remote file against a lookup.
fn check_remote(stat: &Stat, file: &FileEvidence, algo: &str) -> std::result::Result<(), String> {
    let Some(now) = stat.found.get(file.path.as_bytes()) else {
        return Err(if stat.complete {
            "no longer exists".to_string()
        } else {
            format!("cannot be read on the remote ({})", stat.stderr)
        });
    };
    if now.size != file.size {
        return Err(format!(
            "size changed since scan ({} -> {} bytes)",
            file.size, now.size
        ));
    }
    let planned = file
        .hashes
        .get(algo)
        .ok_or_else(|| format!("the plan has no {algo} digest for it"))?;
    let current = now
        .hashes
        .get(&HashKind::parse(algo))
        .ok_or_else(|| format!("the remote listed no {algo} digest for it"))?;
    if current != planned {
        return Err("content changed since scan (hash mismatch)".to_string());
    }
    Ok(())
}

fn count_done(report: &mut DedupeResult, action: &Action) {
    match action.op {
        Op::Delete => {
            report.deleted += 1;
            report.space_freed += action.file.size;
        }
        Op::Move => report.moved += 1,
        Op::Archive => report.archived += 1,
        Op::Symlink => {
            report.symlinked += 1;
            report.space_freed += action.file.size;
        }
    }
}

fn describe(action: &Action) -> String {
    match &action.to {
        Some(to) => format!(
            "{} {} -> {}",
            action.op.as_str(),
            action.file.path.display(),
            to.display()
        ),
        None => format!("{} {}", action.op.as_str(), action.file.path.display()),
    }
}

impl<'a> Applier<'a> {
    /// `execute`: change files (else report only: run the gate, change and
    /// record nothing). `journal`: where actions are recorded and done
    /// actions looked up (read-only is fine when not executing).
    pub fn new(
        execute: bool,
        journal: Option<Journal>,
        local: &'a dyn Mutator,
        remotes: Remotes,
    ) -> Self {
        Self {
            execute,
            journal,
            local,
            remotes,
        }
    }

    /// Give the journal back (tests inspect it).
    pub fn into_journal(self) -> Option<Journal> {
        self.journal
    }

    /// Apply `plan`, whose file has id `plan_id` (and was read from `file`).
    pub fn apply(
        &mut self,
        plan: &Plan,
        plan_id: &str,
        file: Option<&str>,
    ) -> Result<DedupeResult> {
        if self.execute
            && let Some(j) = &self.journal
        {
            j.start_plan(plan_id, file)?;
        }
        self.apply_groups(plan_id, &plan.groups)
    }

    /// Apply `groups` (the actions of a plan with id `plan_id`).
    pub fn apply_groups(&mut self, plan_id: &str, groups: &[Group]) -> Result<DedupeResult> {
        let done: HashSet<String> = match &self.journal {
            Some(j) => j.done(plan_id)?,
            None => HashSet::new(),
        };
        let mut report = DedupeResult::default();
        let mut remote: BTreeMap<&str, Vec<(&Group, Vec<&Action>)>> = BTreeMap::new();
        for group in groups {
            let pending: Vec<&Action> = group
                .actions
                .iter()
                .filter(|a| {
                    let skip = done.contains(&a.id);
                    if skip {
                        info!("Already done: {}", describe(a));
                        report.already_done += 1;
                    }
                    !skip
                })
                .collect();
            if pending.is_empty() {
                continue;
            }
            // Nothing inside an archive is ever changed or relied on as the
            // kept copy, whatever the group's kind says.
            let in_archive = |k: &super::Key| is_member_key(k.as_bytes());
            if in_archive(&group.keep.path)
                || pending
                    .iter()
                    .any(|a| in_archive(&a.file.path) || a.to.as_ref().is_some_and(in_archive))
            {
                for a in pending {
                    let why = format!(
                        "{}: the group names a file inside an archive; archives are read-only",
                        describe(a)
                    );
                    self.refuse(plan_id, group, a, why, &mut report)?;
                }
                continue;
            }
            match group.kind.as_str() {
                KIND_LOCAL => self.apply_local(plan_id, group, &pending, &mut report)?,
                KIND_RCLONE => remote
                    .entry(group.source.as_str())
                    .or_default()
                    .push((group, pending)),
                other => {
                    let why = format!("source kind {other:?} cannot be acted on");
                    for a in pending {
                        self.refuse(plan_id, group, a, why.clone(), &mut report)?;
                    }
                }
            }
        }
        for (source, items) in remote {
            self.apply_remote(plan_id, source, items, &mut report)?;
        }
        Ok(report)
    }

    fn refuse(
        &mut self,
        plan_id: &str,
        group: &Group,
        action: &Action,
        message: String,
        report: &mut DedupeResult,
    ) -> Result<()> {
        warn!("{message}");
        if self.execute
            && let Some(j) = &mut self.journal
        {
            j.refuse(plan_id, &[(&entry(group, action), message.as_str())])?;
        }
        report.refused.push(message);
        report.skipped += 1;
        Ok(())
    }

    /// Run `actions` of one source: record them as pending, run `run` on
    /// them, record each outcome and count it.
    fn run_recorded(
        &mut self,
        plan_id: &str,
        items: &[(&Group, &Action)],
        report: &mut DedupeResult,
        run: impl FnOnce(&Self) -> Vec<Result<()>>,
    ) -> Result<()> {
        if let Some(j) = &mut self.journal {
            let entries: Vec<journal::Entry> = items.iter().map(|(g, a)| entry(g, a)).collect();
            j.begin(plan_id, &entries.iter().collect::<Vec<_>>())?;
        }
        let results = run(self);
        let mut outcomes: Vec<(String, Status, Option<String>)> = Vec::new();
        for ((_, action), result) in items.iter().zip(results) {
            match result {
                Ok(()) => {
                    info!("Done: {}", describe(action));
                    count_done(report, action);
                    outcomes.push((action.id.clone(), Status::Done, None));
                }
                Err(e) => {
                    let msg = format!("Failed to {}: {e:#}", describe(action));
                    error!("{msg}");
                    report.failed += 1;
                    report.failures.push(msg.clone());
                    outcomes.push((action.id.clone(), Status::Failed, Some(msg)));
                }
            }
        }
        if let Some(j) = &mut self.journal {
            let outcomes: Vec<(&str, Status, Option<&str>)> = outcomes
                .iter()
                .map(|(id, s, d)| (id.as_str(), *s, d.as_deref()))
                .collect();
            j.finish(plan_id, &outcomes)?;
        }
        Ok(())
    }

    fn apply_local(
        &mut self,
        plan_id: &str,
        group: &Group,
        pending: &[&Action],
        report: &mut DedupeResult,
    ) -> Result<()> {
        let keep_shown = group.keep.path.display();
        // Full check of the kept file, including a re-hash, once per group.
        let keep = local_record(&group.keep).and_then(|k| verify_unchanged(&k, true).map(|_| k));
        let keep = match keep {
            Ok(k) => k,
            Err(reason) => {
                for a in pending {
                    let msg = format!(
                        "Kept file {keep_shown} failed the safety check ({reason}); refusing {}",
                        a.file.path.display()
                    );
                    self.refuse(plan_id, group, a, msg, report)?;
                }
                return Ok(());
            }
        };
        for &action in pending {
            let dup_shown = action.file.path.display();
            let gate = local_record(&action.file).and_then(|dup| {
                if is_missing(&dup.path) {
                    Err("no longer exists".to_string())
                } else {
                    check_pair(&keep, &dup)
                }
            });
            if let Err(reason) = gate {
                let msg = format!("Refusing {dup_shown} (kept: {keep_shown}): {reason}");
                self.refuse(plan_id, group, action, msg, report)?;
                continue;
            }
            if !self.execute {
                info!("[REPORT ONLY] Would {}", describe(action));
                count_done(report, action);
                continue;
            }
            let keep_path = keep.path.clone();
            self.run_recorded(plan_id, &[(group, action)], report, |me| {
                let result = match action.op {
                    Op::Delete => me.local.delete(action.file.path.as_bytes()),
                    Op::Move | Op::Archive => {
                        let to = action.to.as_ref().expect("checked when the plan was read");
                        me.local.move_to(action.file.path.as_bytes(), to.as_bytes())
                    }
                    Op::Symlink => replace_with_symlink(&keep_path, &action.file.path.path_buf()),
                };
                vec![result]
            })?;
        }
        Ok(())
    }

    fn apply_remote(
        &mut self,
        plan_id: &str,
        source: &str,
        items: Vec<(&Group, Vec<&Action>)>,
        report: &mut DedupeResult,
    ) -> Result<()> {
        let refuse_all = |me: &mut Self, why: &str, report: &mut DedupeResult| -> Result<()> {
            for (group, actions) in &items {
                for a in actions {
                    let msg = format!("Refusing {}: {why}", a.file.path.display());
                    me.refuse(plan_id, group, a, msg, report)?;
                }
            }
            Ok(())
        };
        // One lookup for every kept file and duplicate of this remote.
        let lookup = match self.remotes.get(source) {
            Err(why) => return refuse_all(self, &why, report),
            Ok(src) => {
                let mut keys: Vec<&[u8]> = Vec::new();
                let mut algos: Vec<HashKind> = Vec::new();
                for (group, actions) in &items {
                    keys.push(group.keep.path.as_bytes());
                    keys.extend(actions.iter().map(|a| a.file.path.as_bytes()));
                    let algo = HashKind::parse(&group.algo);
                    if !algos.contains(&algo) {
                        algos.push(algo);
                    }
                }
                keys.sort();
                keys.dedup();
                src.stat_many(&keys, &algos)
            }
        };
        let stat = match lookup {
            Ok(stat) => stat,
            Err(e) => {
                let why = format!("cannot look the files up on remote '{source}': {e:#}");
                return refuse_all(self, &why, report);
            }
        };

        let mut passing: Vec<(&Group, &Action)> = Vec::new();
        for (group, actions) in &items {
            let keep_shown = group.keep.path.display();
            if let Err(reason) = check_remote(&stat, &group.keep, &group.algo) {
                for a in actions {
                    let msg = format!(
                        "Kept file {keep_shown} failed the safety check ({reason}); refusing {}",
                        a.file.path.display()
                    );
                    self.refuse(plan_id, group, a, msg, report)?;
                }
                continue;
            }
            for &a in actions {
                let gate = if a.file.hashes.get(&group.algo) != group.keep.hashes.get(&group.algo) {
                    Err(format!(
                        "the plan's {} digests of the two files differ",
                        group.algo
                    ))
                } else {
                    check_remote(&stat, &a.file, &group.algo)
                };
                match gate {
                    Err(reason) => {
                        let msg = format!(
                            "Refusing {} (kept: {keep_shown}): {reason}",
                            a.file.path.display()
                        );
                        self.refuse(plan_id, group, a, msg, report)?;
                    }
                    Ok(()) if !self.execute => {
                        info!("[REPORT ONLY] Would {}", describe(a));
                        count_done(report, a);
                    }
                    Ok(()) => passing.push((group, a)),
                }
            }
        }
        if passing.is_empty() {
            return Ok(());
        }

        let (deletes, moves): (Vec<_>, Vec<_>) =
            passing.into_iter().partition(|(_, a)| a.op == Op::Delete);
        if !deletes.is_empty() {
            self.run_recorded(plan_id, &deletes, report, |me| {
                let Some(src) = me.remotes_get_cached(source) else {
                    unreachable!("the remote was opened above")
                };
                let Some(m) = src.mutator() else {
                    unreachable!("read-write remotes have a mutator")
                };
                let keys: Vec<&[u8]> = deletes
                    .iter()
                    .map(|(_, a)| a.file.path.as_bytes())
                    .collect();
                m.delete_batch(&keys)
            })?;
        }
        for item in moves {
            self.run_recorded(plan_id, &[item], report, |me| {
                let Some(src) = me.remotes_get_cached(source) else {
                    unreachable!("the remote was opened above")
                };
                let Some(m) = src.mutator() else {
                    unreachable!("read-write remotes have a mutator")
                };
                let (_, a) = item;
                let to = a.to.as_ref().expect("checked when the plan was read");
                vec![m.move_to(a.file.path.as_bytes(), to.as_bytes())]
            })?;
        }
        Ok(())
    }

    /// A remote already opened by [`Remotes::get`].
    fn remotes_get_cached(&self, name: &str) -> Option<&RcloneSource> {
        self.remotes.opened.get(name)?.as_ref().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dedupe::DedupeStrategy;
    use crate::plan::{Key, finish_groups, group_with_actions};
    use crate::storage::local::LocalFs;
    use std::fs;

    fn evidence(path: &std::path::Path) -> FileEvidence {
        let info = FileInfo::from_path(path).unwrap();
        FileEvidence {
            path: Key::from(path),
            size: info.size,
            mtime_ns: i64::try_from(info.modified.as_nanosecond()).ok(),
            hashes: BTreeMap::from([(HASH_ALGO.to_string(), info.hash)]),
        }
    }

    fn plan_for(strategy: &DedupeStrategy, paths: &[&std::path::Path]) -> Plan {
        let mut plan = Plan::new(strategy);
        let files: Vec<FileEvidence> = paths.iter().map(|p| evidence(p)).collect();
        let digest = files[0].hashes[HASH_ALGO].clone();
        plan.groups.push(group_with_actions(
            strategy, "local", KIND_LOCAL, HASH_ALGO, &digest, files,
        ));
        finish_groups(&mut plan.groups);
        plan
    }

    #[test]
    fn test_journal_resume_skips_done_and_retries_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (k, a, b) = (
            dir.path().join("k"),
            dir.path().join("a"),
            dir.path().join("b"),
        );
        for p in [&k, &a, &b] {
            fs::write(p, "same")?;
        }
        let plan = plan_for(&DedupeStrategy::Delete, &[&k, &a, &b]);
        let id = super::super::plan_id(&plan.to_bytes()?);
        // b is changed after the plan: refused.
        fs::write(&b, "changed")?;

        let mut applier = Applier::new(
            true,
            Some(Journal::open_in_memory()?),
            &LocalFs,
            Remotes::none(),
        );
        let first = applier.apply(&plan, &id, None)?;
        assert_eq!((first.deleted, first.refused.len()), (1, 1));
        assert!(!a.exists() && b.exists());

        let second = applier.apply(&plan, &id, None)?;
        assert_eq!(second.already_done, 1);
        assert_eq!((second.deleted, second.refused.len()), (0, 1));

        let journal = applier.into_journal().unwrap();
        let rows = journal.rows(&id)?;
        let statuses: Vec<(Vec<u8>, Status, u32)> = rows
            .iter()
            .map(|r| (r.entry.path.clone(), r.status, r.attempts))
            .collect();
        assert!(statuses.contains(&(Key::from(a.as_path()).0, Status::Done, 1)));
        assert!(statuses.contains(&(Key::from(b.as_path()).0, Status::Refused, 2)));
        Ok(())
    }

    #[test]
    fn test_report_only_changes_and_records_nothing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (k, a) = (dir.path().join("k"), dir.path().join("a"));
        fs::write(&k, "same")?;
        fs::write(&a, "same")?;
        let plan = plan_for(&DedupeStrategy::Delete, &[&k, &a]);
        let mut applier = Applier::new(
            false,
            Some(Journal::open_in_memory()?),
            &LocalFs,
            Remotes::none(),
        );
        let report = applier.apply(&plan, "p", None)?;
        assert_eq!(report.deleted, 1, "counted as would-delete");
        assert!(a.exists());
        assert!(applier.into_journal().unwrap().rows("p")?.is_empty());
        Ok(())
    }

    #[test]
    fn test_remote_actions_refused_without_read_write_config() -> Result<()> {
        let mut group = group_with_actions(
            &DedupeStrategy::Delete,
            "pics",
            KIND_RCLONE,
            "md5",
            "ab",
            vec![
                FileEvidence {
                    path: Key(b"pics:a".to_vec()),
                    size: 1,
                    mtime_ns: None,
                    hashes: BTreeMap::from([("md5".into(), "ab".into())]),
                },
                FileEvidence {
                    path: Key(b"pics:b".to_vec()),
                    size: 1,
                    mtime_ns: None,
                    hashes: BTreeMap::from([("md5".into(), "ab".into())]),
                },
            ],
        );
        finish_groups(std::slice::from_mut(&mut group));
        let configs = [RcloneConfig {
            name: "pics".into(),
            remote: "pics:".into(),
            hash_types: vec![],
            config_file: None,
            read_write: false,
            phash: false,
            exclude: vec![],
            extra_args: vec![],
        }];
        for (remotes, expect) in [
            (Remotes::none(), "no [[rclone]] remote named 'pics'"),
            (Remotes::new(&configs), "read-only"),
        ] {
            let mut applier = Applier::new(true, None, &LocalFs, remotes);
            let report = applier.apply_groups("p", std::slice::from_ref(&group))?;
            assert_eq!(report.deleted, 0);
            assert!(report.refused[0].contains(expect), "{:?}", report.refused);
        }
        Ok(())
    }

    /// A hand-made group naming an archive member is refused before any
    /// source is touched, whatever kind it claims: rclone (an `:archive:`
    /// key) or local (a `<zip>!/<member>` key), as duplicate or as kept file.
    #[test]
    fn test_archive_members_are_never_acted_on() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let local = dir.path().join("photo.jpg");
        fs::write(&local, "same")?;
        let ev = |key: &str| FileEvidence {
            path: Key(key.as_bytes().to_vec()),
            size: 4,
            mtime_ns: Some(1),
            hashes: BTreeMap::from([("md5".into(), "ab".into())]),
        };
        let local_key = local.to_string_lossy().into_owned();
        let cases = [
            (
                KIND_RCLONE,
                vec![ev("pics:a.jpg"), ev(":archive:pics:t.zip/a.jpg")],
            ),
            (
                KIND_RCLONE,
                vec![ev(":archive:pics:t.zip/a.jpg"), ev("pics:a.jpg")],
            ),
            (
                KIND_LOCAL,
                vec![ev(&local_key), ev("/d/takeout.zip!/a.jpg")],
            ),
            (
                KIND_LOCAL,
                vec![ev("/d/takeout.zip!/a.jpg"), ev(&local_key)],
            ),
        ];
        for (kind, files) in cases {
            let mut group =
                group_with_actions(&DedupeStrategy::Delete, "src", kind, "md5", "ab", files);
            finish_groups(std::slice::from_mut(&mut group));
            let mut plan = Plan::new(&DedupeStrategy::Delete);
            plan.groups.push(group);
            let mut applier = Applier::new(
                true,
                Some(Journal::open_in_memory()?),
                &LocalFs,
                Remotes::none(),
            );
            let report = applier.apply(&plan, "p", None)?;
            assert_eq!((report.deleted, report.skipped), (0, 1), "{kind}");
            let journal = applier.into_journal().unwrap();
            assert_eq!(journal.rows("p")?[0].status, Status::Refused);
            assert!(
                report.refused[0].contains("inside an archive"),
                "{report:?}"
            );
            assert!(local.exists());
        }
        Ok(())
    }
}
