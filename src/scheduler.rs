//! The heartbeat — fire's runtime.
//!
//! A [`Scheduler`] runs a set of [`Job`]s. Each job fires on its own `interval`
//! (minutes, hours, days — whatever you give it). Before a job runs, the
//! scheduler makes sure everything it [`requires`](Requirement) is *fresh*: if a
//! dependency has never run, or last ran longer ago than its `max_age`, the
//! scheduler runs that dependency first — recursively, so a chain like
//! `A -> B -> C` resolves all the way down before anything actually runs.
//!
//! # Hooking jobs in
//!
//! ```ignore
//! use std::sync::Arc;
//! use std::time::Duration;
//! use fire::scheduler::{Job, Requirement, Scheduler};
//!
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! let mut sched = Scheduler::new();
//! let ok: fire::scheduler::JobBody = Arc::new(|| Box::pin(async { Ok(()) }));
//!
//! sched.register(Job {
//!     name: "sync_prices",
//!     interval: Duration::from_secs(30 * 60),
//!     requires: vec![],
//!     body: ok.clone(),
//! })?;
//! sched.register(Job {
//!     name: "plan",
//!     interval: Duration::from_secs(60 * 60),
//!     requires: vec![Requirement { name: "sync_prices", max_age: Duration::from_secs(30 * 60) }],
//!     body: ok,
//! })?;
//!
//! sched.run().await?; // validates the graph, spawns the jobs, runs forever
//! # Ok(())
//! # }
//! ```
//!
//! # Semantics
//!
//! - **Run-first-then-sleep.** Each job's task runs it once shortly after
//!   startup, *then* sleeps its interval — so a daily job can never "never fire
//!   on restart."
//! - **Freshness, not fixed order.** A job runs when *its* interval says so; it
//!   pulls a dependency only when that dependency is stale relative to *this
//!   job's* `max_age`. Dependencies keep their own independent schedules.
//! - **A failed dependency blocks its dependents.** If `B` fails or times out,
//!   `A` (which requires fresh `B`) does not run; the error is logged.
//! - **No self-overlap.** A job that is still running is never started again; a
//!   dependent that needs it waits for the in-flight run to finish.
//! - **Cycles are rejected.** `A requires B` + `B requires A` fails at
//!   registration, so the runtime can never deadlock on a dependency cycle.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};

/// Default bound for a single job run before it is cancelled; a job may
/// override it with [`Job::timeout`].
const JOB_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// What a job body must return: `Ok(())` on success, or an error describing why
/// it could not complete.
pub type JobOutcome = Result<(), Box<dyn Error + Send + Sync>>;

type JobFuture = Pin<Box<dyn Future<Output = JobOutcome> + Send + 'static>>;

/// A job's body: a closure that does the work. Capture whatever the job needs
/// (broker handles, DB pools, config) by moving clones of them into the closure.
pub type JobBody = Arc<dyn Fn() -> JobFuture + Send + Sync>;

/// "This job requires `name` to have run within the past `max_age`."
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    /// The job this one depends on.
    pub name: &'static str,
    /// How recent that job's last successful run must be.
    pub max_age: Duration,
}

/// A unit of work the heartbeat runs on an interval, once its requirements are
/// fresh.
#[derive(Clone)]
pub struct Job {
    /// Unique identifier; also what [`Requirement`]s point at.
    pub name: &'static str,
    /// How often this job fires.
    pub interval: Duration,
    /// Freshness requirements — the jobs that must be fresh before this runs.
    pub requires: Vec<Requirement>,
    /// How long one run may take before it is cancelled. `None` keeps the
    /// default; long-running jobs (agent pipelines) raise it.
    pub timeout: Option<Duration>,
    /// The work itself.
    pub body: JobBody,
}

/// Why the scheduler refused to start, or a job was rejected at registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerError {
    /// Two jobs were registered under the same name.
    DuplicateName(&'static str),
    /// A job depends on a job that is not registered.
    UnknownDependency {
        job: &'static str,
        dep: &'static str,
    },
    /// The dependency graph contains a cycle (these names, in order, form it).
    Cycle(Vec<&'static str>),
}

impl fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchedulerError::DuplicateName(n) => write!(f, "duplicate job name '{n}'"),
            SchedulerError::UnknownDependency { job, dep } => {
                write!(f, "job '{job}' requires '{dep}', which is not registered")
            }
            SchedulerError::Cycle(path) => write!(f, "dependency cycle: {}", path.join(" -> ")),
        }
    }
}

impl std::error::Error for SchedulerError {}

/// The heartbeat: owns the job registry, the last-run times, and the per-job
/// locks; spawns one self-scheduling task per job when [`run`](Self::run) is
/// called.
pub struct Scheduler {
    /// Plain (not `Arc`) so `register` can mutate it during setup; `run` wraps it
    /// in an `Arc` to share it across the spawned tasks.
    inner: Inner,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

struct Inner {
    /// Registered jobs, by name. Frozen once `run` starts (built during setup).
    jobs: HashMap<&'static str, Arc<Job>>,
    /// Registration order, for deterministic startup.
    order: Vec<&'static str>,
    /// One lock per job, so a job never runs concurrently with itself.
    locks: HashMap<&'static str, Arc<Mutex<()>>>,
    /// When each job last completed successfully. In-memory: a restart simply
    /// makes dependencies look stale, which is safe (they just run again).
    last_run: Mutex<HashMap<&'static str, Instant>>,
}

impl Scheduler {
    /// An empty scheduler.
    pub fn new() -> Self {
        Self {
            inner: Inner {
                jobs: HashMap::new(),
                order: Vec::new(),
                locks: HashMap::new(),
                last_run: Mutex::new(HashMap::new()),
            },
        }
    }

    /// Add a job. Rejects duplicate names and any dependency cycle the new job
    /// would create. Register every job before calling [`run`](Self::run).
    pub fn register(&mut self, job: Job) -> Result<(), SchedulerError> {
        let name = job.name; // Copy; capture before `job` is moved into the registry.
        if self.inner.jobs.contains_key(name) {
            return Err(SchedulerError::DuplicateName(name));
        }
        self.inner.jobs.insert(name, Arc::new(job));
        self.inner.order.push(name);
        self.inner.locks.insert(name, Arc::new(Mutex::new(())));

        // The new job may have closed a cycle; verify the whole graph is still a DAG.
        if let Some(cycle) = find_cycle(&self.inner.jobs) {
            self.inner.jobs.remove(name);
            self.inner.order.retain(|&n| n != name);
            self.inner.locks.remove(name);
            return Err(SchedulerError::Cycle(cycle));
        }
        Ok(())
    }

    /// Validate the graph (every requirement resolves, no cycles), spawn one task
    /// per job, and block forever. Each task loops *run -> sleep(interval)*,
    /// pulling in stale dependencies before each run.
    pub async fn run(self) -> Result<(), SchedulerError> {
        self.validate()?;
        let inner = Arc::new(self.inner);
        for name in inner.order.clone() {
            let inner = inner.clone();
            let interval = inner.jobs[name].interval;
            tokio::spawn(async move {
                loop {
                    if let Err(e) = inner.run_with_deps(name).await {
                        eprintln!("heartbeat: job '{name}' did not run: {e}");
                    }
                    sleep(interval).await;
                }
            });
        }
        // Keep the process (and the runtime) alive; the spawned tasks do the work.
        loop {
            sleep(Duration::from_secs(3600)).await;
        }
    }

    /// Trigger `name` right now, resolving its dependencies first. This is what
    /// each job's own task calls on its interval; it is also handy for tests and
    /// manual triggers.
    pub async fn run_now(&self, name: &'static str) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.inner.run_with_deps(name).await
    }

    /// Every requirement must name a registered job, and the graph must be acyclic.
    fn validate(&self) -> Result<(), SchedulerError> {
        for job in self.inner.jobs.values() {
            for req in &job.requires {
                if !self.inner.jobs.contains_key(req.name) {
                    return Err(SchedulerError::UnknownDependency {
                        job: job.name,
                        dep: req.name,
                    });
                }
            }
        }
        match find_cycle(&self.inner.jobs) {
            Some(cycle) => Err(SchedulerError::Cycle(cycle)),
            None => Ok(()),
        }
    }
}

impl Inner {
    /// Resolve `name`'s requirements (running stale ones first, recursively),
    /// then run `name` itself. Implemented iteratively (explicit stack) so the
    /// future has a known size and stays `Send` — no async recursion, no boxing.
    async fn run_with_deps(&self, name: &'static str) -> Result<(), Box<dyn Error + Send + Sync>> {
        // Each frame is `(job, expanded)`. `expanded == true` means the job's stale
        // dependencies have all been handled; now it is this job's turn to run.
        let mut stack: Vec<(&'static str, bool)> = vec![(name, false)];
        let mut done: Vec<&'static str> = Vec::new(); // jobs run earlier in this call

        while let Some((job_name, expanded)) = stack.pop() {
            if done.contains(&job_name) {
                continue;
            }
            if expanded {
                self.run_self(job_name).await?;
                done.push(job_name);
                continue;
            }
            let job = self.job(job_name)?;
            stack.push((job_name, true));
            // Push stale dependencies; reversed so declaration order is preserved.
            for req in job.requires.iter().rev() {
                if !done.contains(&req.name) && self.needs_run(req.name, req.max_age).await {
                    stack.push((req.name, false));
                }
            }
        }
        Ok(())
    }

    async fn run_self(&self, name: &'static str) -> Result<(), Box<dyn Error + Send + Sync>> {
        let job = self.job(name)?;
        let lock = self
            .locks
            .get(name)
            .expect("lock exists for every registered job");
        let _guard = lock.lock().await;

        let limit = job.timeout.unwrap_or(JOB_TIMEOUT);
        match timeout(limit, (job.body)()).await {
            Ok(outcome) => {
                outcome?;
                self.last_run.lock().await.insert(name, Instant::now());
                Ok(())
            }
            Err(_elapsed) => Err(format!("job '{name}' timed out after {:?}", limit).into()),
        }
    }

    /// True if `name` has never run, or last ran longer ago than `max_age`.
    async fn needs_run(&self, name: &'static str, max_age: Duration) -> bool {
        let last = self.last_run.lock().await;
        match last.get(name) {
            None => true,
            Some(t) => t.elapsed() > max_age,
        }
    }

    fn job(&self, name: &'static str) -> Result<Arc<Job>, Box<dyn Error + Send + Sync>> {
        self.jobs
            .get(name)
            .cloned()
            .ok_or_else(|| -> Box<dyn Error + Send + Sync> {
                format!("job '{name}' is not registered").into()
            })
    }
}

/// Depth-first search for a dependency cycle. Returns the cycle path if one is
/// found. Requirements that name a job which is not registered are ignored —
/// they cannot form a cycle until that job exists (and registering it re-runs
/// this check).
fn find_cycle(jobs: &HashMap<&'static str, Arc<Job>>) -> Option<Vec<&'static str>> {
    // 0 = unvisited, 1 = on the current stack (gray), 2 = fully explored (black).
    let mut state: HashMap<&'static str, u8> = jobs.keys().map(|&n| (n, 0)).collect();
    let mut stack: Vec<&'static str> = Vec::new();
    for &name in jobs.keys() {
        if state[&name] == 0 {
            if let Some(cycle) = dfs(name, jobs, &mut state, &mut stack) {
                return Some(cycle);
            }
        }
    }
    None
}

fn dfs(
    name: &'static str,
    jobs: &HashMap<&'static str, Arc<Job>>,
    state: &mut HashMap<&'static str, u8>,
    stack: &mut Vec<&'static str>,
) -> Option<Vec<&'static str>> {
    state.insert(name, 1);
    stack.push(name);
    if let Some(job) = jobs.get(name) {
        for req in &job.requires {
            match state.get(&req.name).copied() {
                // Gray and reached again => back edge => cycle.
                Some(1) => {
                    let start = stack.iter().position(|&n| n == req.name).unwrap_or(0);
                    return Some(stack[start..].to_vec());
                }
                // Black = already fully explored; no cycle through it.
                Some(2) => {}
                // Unvisited registered job: explore.
                Some(0) => {
                    if let Some(cycle) = dfs(req.name, jobs, state, stack) {
                        return Some(cycle);
                    }
                }
                // Not registered (yet) — cannot form a cycle, skip. Also covers any
                // state value outside 0..=2, which never occurs.
                _ => {}
            }
        }
    }
    stack.pop();
    state.insert(name, 2);
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    /// A job body that records its name into a shared log when it runs.
    fn logging_body(log: Arc<StdMutex<Vec<&'static str>>>, name: &'static str) -> JobBody {
        Arc::new(move || {
            let log = log.clone();
            Box::pin(async move {
                log.lock().unwrap().push(name);
                Ok(())
            })
        })
    }

    fn new_log() -> Arc<StdMutex<Vec<&'static str>>> {
        Arc::new(StdMutex::new(Vec::new()))
    }

    fn job(
        name: &'static str,
        interval_secs: u64,
        requires: Vec<Requirement>,
        body: JobBody,
    ) -> Job {
        Job {
            name,
            interval: Duration::from_secs(interval_secs),
            requires,
            timeout: None,
            body,
        }
    }

    fn req(name: &'static str, max_age_secs: u64) -> Requirement {
        Requirement {
            name,
            max_age: Duration::from_secs(max_age_secs),
        }
    }

    #[tokio::test]
    async fn resolves_dependencies_bottom_up() {
        // A -> B -> C -> D. Triggering A must run D, C, B, A in that order.
        let log = new_log();
        let mut sched = Scheduler::new();
        sched
            .register(job("D", 3600, vec![], logging_body(log.clone(), "D")))
            .unwrap();
        sched
            .register(job(
                "C",
                3600,
                vec![req("D", 1800)],
                logging_body(log.clone(), "C"),
            ))
            .unwrap();
        sched
            .register(job(
                "B",
                3600,
                vec![req("C", 1800)],
                logging_body(log.clone(), "B"),
            ))
            .unwrap();
        sched
            .register(job(
                "A",
                3600,
                vec![req("B", 1800)],
                logging_body(log.clone(), "A"),
            ))
            .unwrap();

        sched.run_now("A").await.unwrap();

        assert_eq!(*log.lock().unwrap(), vec!["D", "C", "B", "A"]);
    }

    #[tokio::test]
    async fn fresh_dependency_is_not_rerun() {
        // A -> B. Run B, then trigger A: B is fresh, so only A runs.
        let log = new_log();
        let mut sched = Scheduler::new();
        sched
            .register(job("B", 3600, vec![], logging_body(log.clone(), "B")))
            .unwrap();
        sched
            .register(job(
                "A",
                3600,
                vec![req("B", 1800)],
                logging_body(log.clone(), "A"),
            ))
            .unwrap();

        sched.run_now("B").await.unwrap();
        assert_eq!(*log.lock().unwrap(), vec!["B"]);

        sched.run_now("A").await.unwrap();
        assert_eq!(*log.lock().unwrap(), vec!["B", "A"]); // B not re-run
    }

    #[tokio::test]
    async fn stale_dependency_is_rerun() {
        // A -> B with a tiny max_age. Run B, wait past max_age, trigger A: B runs again.
        let log = new_log();
        let mut sched = Scheduler::new();
        sched
            .register(job("B", 3600, vec![], logging_body(log.clone(), "B")))
            .unwrap();
        sched
            .register(job(
                "A",
                3600,
                vec![req("B", 0)],
                logging_body(log.clone(), "A"),
            ))
            .unwrap();

        sched.run_now("B").await.unwrap();
        // max_age of 0 means B is always considered stale.
        sched.run_now("A").await.unwrap();
        assert_eq!(*log.lock().unwrap(), vec!["B", "B", "A"]);
    }

    #[tokio::test]
    async fn failed_dependency_blocks_dependent() {
        // A -> B, but B always fails. A must not run.
        let log = new_log();
        let fail: JobBody = Arc::new(|| {
            Box::pin(async { Err::<(), Box<dyn Error + Send + Sync>>("B exploded".into()) })
        });
        let mut sched = Scheduler::new();
        sched.register(job("B", 3600, vec![], fail)).unwrap();
        sched
            .register(job(
                "A",
                3600,
                vec![req("B", 1800)],
                logging_body(log.clone(), "A"),
            ))
            .unwrap();

        let result = sched.run_now("A").await;
        assert!(result.is_err());
        assert!(log.lock().unwrap().is_empty()); // A never ran
    }

    #[tokio::test]
    async fn duplicate_name_is_rejected() {
        let log = new_log();
        let mut sched = Scheduler::new();
        sched
            .register(job("X", 60, vec![], logging_body(log.clone(), "X")))
            .unwrap();
        let err = sched.register(job("X", 60, vec![], logging_body(log.clone(), "X")));
        assert_eq!(err, Err(SchedulerError::DuplicateName("X")));
    }

    #[tokio::test]
    async fn cycle_is_rejected() {
        let log = new_log();
        let mut sched = Scheduler::new();
        // B requires A ...
        sched
            .register(job(
                "A",
                60,
                vec![req("B", 30)],
                logging_body(log.clone(), "A"),
            ))
            .unwrap();
        // ... and now registering B (which A requires) would close the cycle.
        let err = sched.register(job(
            "B",
            60,
            vec![req("A", 30)],
            logging_body(log.clone(), "B"),
        ));
        match err {
            Err(SchedulerError::Cycle(_)) => {}
            other => panic!("expected a cycle, got {other:?}"),
        }
        // The rejected job was rolled back: A is still registered, B is not.
        assert!(sched.run_now("A").await.is_err()); // A's dep B is missing -> error, not a hang
    }

    #[tokio::test]
    async fn unknown_dependency_errors_at_runtime() {
        let log = new_log();
        let mut sched = Scheduler::new();
        sched
            .register(job(
                "A",
                60,
                vec![req("ghost", 30)],
                logging_body(log.clone(), "A"),
            ))
            .unwrap();
        // "ghost" is not registered. Triggering A must surface an error, not hang.
        assert!(sched.run_now("A").await.is_err());
        assert!(log.lock().unwrap().is_empty()); // A never ran
    }
}
