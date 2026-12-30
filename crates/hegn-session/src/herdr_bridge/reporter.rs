//! Asynchronous host-side Herdr CLI reporter.
//!
//! The PTY proxy feeds validated bridge messages into [`HerdrReporter`]. The
//! reporter never runs `herdr` on the PTY thread: it deduplicates transitions,
//! coalesces pending reports into a bounded queue and lets a background worker
//! invoke the CLI. Each report also publishes guarded pane metadata so Herdr
//! shows `hegn · <vm> · <agent>` instead of the bare agent kind. Dropping the
//! reporter releases every agent it reported from the pane before returning (or
//! detaches after a short bounded wait so a slow `herdr` can never hang
//! `hegn attach`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::protocol::{AgentState, KnownHerdrAgent};

const DEFAULT_HERDR_BIN: &str = "herdr";
const MAX_QUEUED_JOBS: usize = 64;
const DROP_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_DISPLAY_AGENT_CHARS: usize = 80;

/// Resolved context of an active Herdr pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrPaneContext {
    /// Binary used for `pane report-agent` / `release-agent` / `report-metadata`.
    pub program: PathBuf,
    /// Host-side pane id (`HERDR_PANE_ID`).
    pub pane_id: String,
}

/// Resolve the active Herdr pane from the current process environment.
///
/// Returns `None` unless `HERDR_ENV=1` and `HERDR_PANE_ID` is non-empty.
/// `HERDR_BIN_PATH` overrides the `herdr` binary when set and non-empty.
pub fn herdr_pane_context() -> Option<HerdrPaneContext> {
    resolve_pane_context(|name| std::env::var(name).ok())
}

fn resolve_pane_context(get: impl Fn(&str) -> Option<String>) -> Option<HerdrPaneContext> {
    if get("HERDR_ENV").as_deref() != Some("1") {
        return None;
    }
    let pane_id = get("HERDR_PANE_ID")?;
    if pane_id.is_empty() {
        return None;
    }
    let program = get("HERDR_BIN_PATH")
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| DEFAULT_HERDR_BIN.to_string());
    Some(HerdrPaneContext {
        program: PathBuf::from(program),
        pane_id,
    })
}

enum Job {
    Report {
        agent: KnownHerdrAgent,
        state: AgentState,
    },
    Release {
        agent: KnownHerdrAgent,
    },
}

struct Inner {
    jobs: VecDeque<Job>,
    last_states: BTreeMap<KnownHerdrAgent, AgentState>,
    active_agents: BTreeSet<KnownHerdrAgent>,
    closed: bool,
    worker_done: bool,
}

/// Asynchronous `herdr pane report-agent` / `release-agent` / `report-metadata`
/// reporter.
pub struct HerdrReporter {
    shared: Arc<(Mutex<Inner>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl HerdrReporter {
    /// Create a reporter for `program` and `pane_id`, starting its worker.
    pub fn new(program: impl Into<PathBuf>, pane_id: impl Into<String>) -> Self {
        Self::create(program.into(), pane_id.into(), None)
    }

    /// Create a reporter that labels agents with `hegn · <vm> · <agent>` in
    /// Herdr's pane metadata.
    pub fn for_vm(
        program: impl Into<PathBuf>,
        pane_id: impl Into<String>,
        vm: impl Into<String>,
    ) -> Self {
        Self::create(program.into(), pane_id.into(), Some(vm.into()))
    }

    fn create(program: PathBuf, pane_id: String, vm: Option<String>) -> Self {
        let shared = Arc::new((
            Mutex::new(Inner {
                jobs: VecDeque::new(),
                last_states: BTreeMap::new(),
                active_agents: BTreeSet::new(),
                closed: false,
                worker_done: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let worker = {
            let source = source_id();
            thread::Builder::new()
                .name("hegn-herdr-reporter".to_string())
                .spawn(move || worker_loop(worker_shared, program, pane_id, source, vm))
                .ok()
        };
        if worker.is_none() {
            let mut inner = shared.0.lock().unwrap_or_else(|p| p.into_inner());
            inner.closed = true;
            inner.worker_done = true;
        }
        Self { shared, worker }
    }

    /// Create a reporter from `HERDR_ENV`, `HERDR_PANE_ID` and
    /// `HERDR_BIN_PATH`, or `None` when not running inside a Herdr pane.
    pub fn from_env() -> Option<Self> {
        let context = herdr_pane_context()?;
        Some(Self::new(context.program, context.pane_id))
    }

    /// Create a reporter from the environment that labels agents with the VM
    /// name, or `None` when not running inside a Herdr pane.
    pub fn from_env_for_vm(vm: &str) -> Option<Self> {
        let context = herdr_pane_context()?;
        Some(Self::for_vm(context.program, context.pane_id, vm))
    }

    /// Report an agent state transition.
    ///
    /// Consecutive identical states for the same agent are dropped. Queued
    /// reports for an agent are coalesced so only the latest pending state is
    /// sent. This never blocks on `herdr` execution.
    pub fn report(&self, agent: KnownHerdrAgent, state: AgentState) {
        let (mutex, condvar) = &*self.shared;
        let mut inner = mutex.lock().unwrap_or_else(|poison| poison.into_inner());
        if inner.closed || inner.last_states.get(&agent) == Some(&state) {
            return;
        }
        if enqueue_report(&mut inner.jobs, agent, state) {
            inner.last_states.insert(agent, state);
            inner.active_agents.insert(agent);
            condvar.notify_one();
        }
    }

    /// Release an agent from the pane if it was previously reported.
    pub fn release(&self, agent: KnownHerdrAgent) {
        let (mutex, condvar) = &*self.shared;
        let mut inner = mutex.lock().unwrap_or_else(|poison| poison.into_inner());
        if inner.closed || !inner.active_agents.remove(&agent) {
            return;
        }
        inner.last_states.remove(&agent);
        enqueue_release(&mut inner.jobs, agent);
        condvar.notify_one();
    }
}

impl Drop for HerdrReporter {
    fn drop(&mut self) {
        let (mutex, condvar) = &*self.shared;
        let mut inner = mutex.lock().unwrap_or_else(|poison| poison.into_inner());
        inner.closed = true;
        let active: Vec<KnownHerdrAgent> = inner.active_agents.iter().copied().collect();
        inner.active_agents.clear();
        inner.last_states.clear();
        for agent in active {
            enqueue_release(&mut inner.jobs, agent);
        }
        condvar.notify_all();

        let deadline = Instant::now() + DROP_TIMEOUT;
        while !inner.worker_done && self.worker.is_some() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (guard, _) = condvar
                .wait_timeout(inner, remaining)
                .unwrap_or_else(|poison| poison.into_inner());
            inner = guard;
        }
        let worker_done = inner.worker_done;
        drop(inner);
        if worker_done && let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        // Otherwise the bounded wait elapsed; dropping the JoinHandle detaches
        // the worker so attach never hangs on a stuck `herdr` binary.
    }
}

fn source_id() -> String {
    format!("hegn:{}", std::process::id())
}

fn metadata_source_id() -> String {
    format!("hegn-meta:{}", std::process::id())
}

/// Visible Herdr agent name for a guest: `hegn · <vm> · <agent>`.
///
/// Herdr strips control characters and caps metadata text at 80 characters;
/// normalising here keeps the command argument bounded and deterministic too.
fn display_agent_label(vm: &str, agent: KnownHerdrAgent) -> String {
    let vm: String = vm.chars().filter(|ch| !ch.is_control()).collect();
    let prefix = "hegn · ";
    let suffix = format!(" · {}", agent.as_str());
    let budget =
        MAX_DISPLAY_AGENT_CHARS.saturating_sub(prefix.chars().count() + suffix.chars().count());
    let vm: String = vm.trim().chars().take(budget).collect();
    let vm = vm.trim_end();
    if vm.is_empty() {
        format!("hegn{suffix}")
    } else {
        format!("{prefix}{vm}{suffix}")
    }
}

/// Enqueue a report, coalescing a pending report for the same agent.
///
/// Returns whether the report was accepted into the bounded queue.
fn enqueue_report(jobs: &mut VecDeque<Job>, agent: KnownHerdrAgent, state: AgentState) -> bool {
    // Only coalesce a report that comes after any queued release for the same
    // agent; a release followed by a report must keep that order.
    let search_start = jobs
        .iter()
        .rposition(|job| matches!(job, Job::Release { agent: released } if *released == agent))
        .map_or(0, |index| index + 1);
    let accepted = if let Some(offset) = jobs
        .iter()
        .skip(search_start)
        .position(|job| matches!(job, Job::Report { agent: queued, .. } if *queued == agent))
    {
        jobs[search_start + offset] = Job::Report { agent, state };
        true
    } else if jobs.len() < MAX_QUEUED_JOBS {
        jobs.push_back(Job::Report { agent, state });
        true
    } else if let Some(index) = jobs
        .iter()
        .position(|job| matches!(job, Job::Report { .. }))
    {
        // Bounded queue: evict the oldest report if one is queued. If only
        // releases are pending, drop this report instead of growing the queue.
        jobs.remove(index);
        jobs.push_back(Job::Report { agent, state });
        true
    } else {
        false
    };
    debug_assert!(jobs.len() <= MAX_QUEUED_JOBS);
    accepted
}

/// Enqueue a release, coalescing pending releases for the same agent.
///
/// Older pending releases for the agent are dropped and at most the earliest
/// pending report is kept (so the first report still precedes the final
/// release), keeping repeated report/release cycles strictly bounded. The
/// oldest queued job is evicted if the queue is full.
fn enqueue_release(jobs: &mut VecDeque<Job>, agent: KnownHerdrAgent) {
    jobs.retain(|job| !matches!(job, Job::Release { agent: released } if *released == agent));
    let mut kept_report = false;
    jobs.retain(|job| match job {
        Job::Report {
            agent: reported, ..
        } if *reported == agent => {
            if kept_report {
                false
            } else {
                kept_report = true;
                true
            }
        }
        _ => true,
    });
    while jobs.len() >= MAX_QUEUED_JOBS {
        jobs.pop_front();
    }
    jobs.push_back(Job::Release { agent });
    debug_assert!(jobs.len() <= MAX_QUEUED_JOBS);
}

fn worker_loop(
    shared: Arc<(Mutex<Inner>, Condvar)>,
    program: PathBuf,
    pane_id: String,
    source: String,
    vm: Option<String>,
) {
    let (mutex, condvar) = &*shared;
    let metadata_source = metadata_source_id();
    loop {
        let job = {
            let mut inner = mutex.lock().unwrap_or_else(|poison| poison.into_inner());
            loop {
                if let Some(job) = inner.jobs.pop_front() {
                    break job;
                }
                if inner.closed {
                    inner.worker_done = true;
                    condvar.notify_all();
                    return;
                }
                inner = condvar
                    .wait(inner)
                    .unwrap_or_else(|poison| poison.into_inner());
            }
        };
        execute_job(
            &program,
            &pane_id,
            &source,
            &metadata_source,
            vm.as_deref(),
            job,
        );
    }
}

fn herdr_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn execute_job(
    program: &Path,
    pane_id: &str,
    source: &str,
    metadata_source: &str,
    vm: Option<&str>,
    job: Job,
) {
    match job {
        Job::Report { agent, state } => {
            let seq = next_seq();
            let mut command = herdr_command(program);
            command
                .arg("pane")
                .arg("report-agent")
                .arg(pane_id)
                .arg("--source")
                .arg(source)
                .arg("--agent")
                .arg(agent.as_str())
                .arg("--state")
                .arg(state.herdr_state())
                .arg("--seq")
                .arg(seq.to_string());
            // Herdr failures (missing binary, rejected pane, ...) are ignored
            // so the agent session and PTY never break.
            let _ = command.status();
            if let Some(vm) = vm {
                // Guard the display name with the agent kind and our report
                // source so Herdr hides it automatically when the agent exits
                // or another source replaces it.
                let mut metadata = herdr_command(program);
                metadata
                    .arg("pane")
                    .arg("report-metadata")
                    .arg(pane_id)
                    .arg("--source")
                    .arg(metadata_source)
                    .arg("--agent")
                    .arg(agent.as_str())
                    .arg("--applies-to-source")
                    .arg(source)
                    .arg("--display-agent")
                    .arg(display_agent_label(vm, agent));
                let _ = metadata.status();
            }
        }
        Job::Release { agent } => {
            let seq = next_seq();
            let mut command = herdr_command(program);
            command
                .arg("pane")
                .arg("release-agent")
                .arg(pane_id)
                .arg("--source")
                .arg(source)
                .arg("--agent")
                .arg(agent.as_str())
                .arg("--seq")
                .arg(seq.to_string());
            let _ = command.status();
        }
    }
}

/// Next strictly monotonic sequence number, seeded from Unix milliseconds.
fn next_seq() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(1)
        .max(1);
    let mut current = LAST.load(Ordering::Relaxed);
    loop {
        let next = if current == 0 { now } else { current + 1 };
        match LAST.compare_exchange_weak(current, next, Ordering::SeqCst, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => current = actual,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        path
    }

    fn fake_herdr(dir: &Path, log: &Path) -> PathBuf {
        let escaped = log.display().to_string().replace('\'', "'\\''");
        write_script(
            dir,
            "fake-herdr",
            &format!("printf '%s\\n' \"$*\" >> '{escaped}'\n"),
        )
    }

    fn wait_for_lines(path: &Path, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let count = std::fs::read_to_string(path)
                .map(|text| text.lines().count())
                .unwrap_or(0);
            if count >= expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {expected} herdr calls, saw {count}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |name: &str| map.get(name).cloned()
    }

    #[test]
    fn pane_context_requires_herdr_env_and_non_empty_pane_id() {
        assert!(resolve_pane_context(env_from(&[])).is_none());
        assert!(resolve_pane_context(env_from(&[("HERDR_ENV", "1")])).is_none());
        assert!(
            resolve_pane_context(env_from(&[("HERDR_ENV", "1"), ("HERDR_PANE_ID", "")])).is_none()
        );
        assert!(
            resolve_pane_context(env_from(&[("HERDR_ENV", "0"), ("HERDR_PANE_ID", "pane")]))
                .is_none()
        );

        let default =
            resolve_pane_context(env_from(&[("HERDR_ENV", "1"), ("HERDR_PANE_ID", "pane-1")]))
                .expect("active pane");
        assert_eq!(default.pane_id, "pane-1");
        assert_eq!(default.program, PathBuf::from("herdr"));

        let custom = resolve_pane_context(env_from(&[
            ("HERDR_ENV", "1"),
            ("HERDR_PANE_ID", "pane-2"),
            ("HERDR_BIN_PATH", "/opt/herdr/bin/herdr"),
        ]))
        .expect("active pane");
        assert_eq!(custom.program, PathBuf::from("/opt/herdr/bin/herdr"));
    }

    #[test]
    fn reports_monotonic_seq_dedupes_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("herdr.log");
        let herdr = fake_herdr(dir.path(), &log);
        let source = source_id();

        let reporter = HerdrReporter::new(&herdr, "pane-42");
        reporter.report(KnownHerdrAgent::Claude, AgentState::Working);
        wait_for_lines(&log, 1);
        // Identical consecutive transitions are deduplicated.
        reporter.report(KnownHerdrAgent::Claude, AgentState::Working);
        reporter.report(KnownHerdrAgent::Claude, AgentState::Working);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
        reporter.report(KnownHerdrAgent::Claude, AgentState::Blocked);
        wait_for_lines(&log, 2);
        drop(reporter);

        let lines: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[0].starts_with(&format!(
                "pane report-agent pane-42 --source {source} --agent claude --state working --seq "
            )),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].starts_with(&format!(
                "pane report-agent pane-42 --source {source} --agent claude --state blocked --seq "
            )),
            "{}",
            lines[1]
        );
        assert!(
            lines[2].starts_with(&format!(
                "pane release-agent pane-42 --source {source} --agent claude --seq "
            )),
            "{}",
            lines[2]
        );

        let seq0: u64 = lines[0].rsplit(' ').next().unwrap().parse().unwrap();
        let seq1: u64 = lines[1].rsplit(' ').next().unwrap().parse().unwrap();
        let seq2: u64 = lines[2].rsplit(' ').next().unwrap().parse().unwrap();
        assert!(seq0 > 0);
        assert!(seq1 > seq0, "{seq1} !> {seq0}");
        assert!(seq2 > seq1, "{seq2} !> {seq1}");
    }

    #[test]
    fn reports_guarded_vm_display_metadata_for_each_report() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("herdr.log");
        let herdr = fake_herdr(dir.path(), &log);
        let source = source_id();
        let metadata_source = metadata_source_id();

        let reporter = HerdrReporter::for_vm(&herdr, "pane-5", "main");
        reporter.report(KnownHerdrAgent::Opencode, AgentState::Working);
        wait_for_lines(&log, 2);
        drop(reporter);

        let lines: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[0].starts_with(&format!(
                "pane report-agent pane-5 --source {source} --agent opencode --state working --seq "
            )),
            "{}",
            lines[0]
        );
        assert_eq!(
            lines[1],
            format!(
                "pane report-metadata pane-5 --source {metadata_source} --agent opencode \
                 --applies-to-source {source} --display-agent hegn · main · opencode"
            )
        );
        assert!(
            lines[2].starts_with(&format!(
                "pane release-agent pane-5 --source {source} --agent opencode --seq "
            )),
            "{}",
            lines[2]
        );
    }

    #[test]
    fn display_agent_label_marks_hegn_and_bounds_vm_names() {
        assert_eq!(
            display_agent_label("main", KnownHerdrAgent::Opencode),
            "hegn · main · opencode"
        );
        assert_eq!(
            display_agent_label("main", KnownHerdrAgent::Claude),
            "hegn · main · claude"
        );
        assert_eq!(
            display_agent_label("", KnownHerdrAgent::Codex),
            "hegn · codex"
        );
        assert_eq!(
            display_agent_label("ma\nin\x07", KnownHerdrAgent::Pi),
            "hegn · main · pi"
        );

        let long = "v".repeat(200);
        let label = display_agent_label(&long, KnownHerdrAgent::Opencode);
        assert_eq!(label.chars().count(), MAX_DISPLAY_AGENT_CHARS);
        assert!(label.starts_with("hegn · vvv"), "{label}");
        assert!(label.ends_with(" · opencode"), "{label}");
    }

    #[test]
    fn done_is_reported_to_herdr_as_idle() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("herdr.log");
        let herdr = fake_herdr(dir.path(), &log);
        let source = source_id();

        let reporter = HerdrReporter::new(&herdr, "pane-7");
        reporter.report(KnownHerdrAgent::Codex, AgentState::Done);
        drop(reporter);

        let text = std::fs::read_to_string(&log).unwrap();
        let first = text.lines().next().unwrap();
        assert!(
            first.starts_with(&format!(
                "pane report-agent pane-7 --source {source} --agent codex --state idle --seq "
            )),
            "{first}"
        );
        let release = text.lines().nth(1).unwrap();
        assert!(
            release.starts_with(&format!(
                "pane release-agent pane-7 --source {source} --agent codex --seq "
            )),
            "{release}"
        );
    }

    #[test]
    fn drop_without_reports_does_not_release() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("herdr.log");
        let herdr = fake_herdr(dir.path(), &log);
        let reporter = HerdrReporter::new(&herdr, "pane-1");
        drop(reporter);
        assert!(!log.exists());
    }

    #[test]
    fn explicit_release_is_not_duplicated_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("herdr.log");
        let herdr = fake_herdr(dir.path(), &log);
        let source = source_id();

        let reporter = HerdrReporter::new(&herdr, "pane-3");
        reporter.report(KnownHerdrAgent::Pi, AgentState::Idle);
        reporter.release(KnownHerdrAgent::Pi);
        reporter.release(KnownHerdrAgent::Pi);
        drop(reporter);

        let lines: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("report-agent pane-3"));
        assert!(
            lines[1].starts_with(&format!(
                "pane release-agent pane-3 --source {source} --agent pi --seq "
            )),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn repeated_report_release_cycles_stay_bounded() {
        let mut jobs = VecDeque::new();
        let agent = KnownHerdrAgent::Claude;
        for iteration in 0..10_000 {
            let state = if iteration % 2 == 0 {
                AgentState::Working
            } else {
                AgentState::Blocked
            };
            assert!(enqueue_report(&mut jobs, agent, state));
            enqueue_release(&mut jobs, agent);
            assert!(jobs.len() <= MAX_QUEUED_JOBS, "{}", jobs.len());
            assert!(jobs.len() <= 2, "{}", jobs.len());
        }
        assert_eq!(jobs.len(), 2);
        assert!(matches!(
            jobs.front(),
            Some(Job::Report {
                agent: reported,
                state: AgentState::Working,
            }) if *reported == agent
        ));
        assert!(matches!(
            jobs.back(),
            Some(Job::Release { agent: released }) if *released == agent
        ));
    }

    #[test]
    fn releases_coalesce_and_keep_earliest_report_first() {
        let mut jobs = VecDeque::new();
        let agent = KnownHerdrAgent::Codex;
        assert!(enqueue_report(&mut jobs, agent, AgentState::Working));
        enqueue_release(&mut jobs, agent);
        assert!(enqueue_report(&mut jobs, agent, AgentState::Blocked));
        enqueue_release(&mut jobs, agent);

        assert_eq!(jobs.len(), 2);
        assert!(matches!(
            jobs.front(),
            Some(Job::Report {
                agent: reported,
                state: AgentState::Working,
            }) if *reported == agent
        ));
        assert!(matches!(
            jobs.back(),
            Some(Job::Release { agent: released }) if *released == agent
        ));
    }

    #[test]
    fn multi_agent_cycles_and_full_queue_release_stay_bounded() {
        let mut jobs = VecDeque::new();
        for _ in 0..1_000 {
            for agent in KnownHerdrAgent::ALL {
                assert!(enqueue_report(&mut jobs, agent, AgentState::Working));
                enqueue_release(&mut jobs, agent);
                assert!(jobs.len() <= MAX_QUEUED_JOBS, "{}", jobs.len());
            }
        }
        assert_eq!(jobs.len(), KnownHerdrAgent::ALL.len() * 2);

        // A full queue still accepts a release by evicting the oldest job.
        let mut full = VecDeque::new();
        for _ in 0..MAX_QUEUED_JOBS {
            full.push_back(Job::Release {
                agent: KnownHerdrAgent::Claude,
            });
        }
        enqueue_release(&mut full, KnownHerdrAgent::Pi);
        assert_eq!(full.len(), MAX_QUEUED_JOBS);
        assert!(matches!(
            full.front(),
            Some(Job::Release { agent }) if *agent == KnownHerdrAgent::Claude
        ));
        assert!(matches!(
            full.back(),
            Some(Job::Release { agent }) if *agent == KnownHerdrAgent::Pi
        ));
    }

    #[test]
    fn missing_herdr_binary_is_ignored() {
        let reporter = HerdrReporter::new("/nonexistent/herdr", "pane-1");
        reporter.report(KnownHerdrAgent::Claude, AgentState::Working);
        reporter.release(KnownHerdrAgent::Claude);
        drop(reporter);
    }

    #[test]
    fn sequence_numbers_are_strictly_increasing() {
        let mut previous = next_seq();
        for _ in 0..100 {
            let next = next_seq();
            assert!(next > previous, "{next} !> {previous}");
            previous = next;
        }
    }
}
