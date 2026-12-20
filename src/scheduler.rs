use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};

const JOB_TIMEOUT: Duration = Duration::from_secs(15 * 60);

pub type JobOutcome = Result<(), Box<dyn Error + Send + Sync>>;

type JobFuture = Pin<Box<dyn Future<Output = JobOutcome> + Send + 'static>>;

pub type JobBody = Arc<dyn Fn() -> JobFuture + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    pub name: &'static str,
    pub max_age: Duration,
}

#[derive(Clone)]
pub struct Job {
    pub name: &'static str,
    pub interval: Duration,
    pub requires: Vec<Requirement>,
    pub timeout: Option<Duration>,
    pub body: JobBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerError {
    DuplicateName(&'static str),
    UnknownDependency {
        job: &'static str,
        dep: &'static str,
    },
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

pub struct Scheduler {
    inner: Inner,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

struct Inner {
    jobs: HashMap<&'static str, Arc<Job>>,
    order: Vec<&'static str>,
    locks: HashMap<&'static str, Arc<Mutex<()>>>,
    last_run: Mutex<HashMap<&'static str, Instant>>,
}

impl Scheduler {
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

    pub fn register(&mut self, job: Job) -> Result<(), SchedulerError> {
        let name = job.name;
        if self.inner.jobs.contains_key(name) {
            return Err(SchedulerError::DuplicateName(name));
        }
        self.inner.jobs.insert(name, Arc::new(job));
        self.inner.order.push(name);
        self.inner.locks.insert(name, Arc::new(Mutex::new(())));

        if let Some(cycle) = find_cycle(&self.inner.jobs) {
            self.inner.jobs.remove(name);
            self.inner.order.retain(|&n| n != name);
            self.inner.locks.remove(name);
            return Err(SchedulerError::Cycle(cycle));
        }
        Ok(())
    }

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
        loop {
            sleep(Duration::from_secs(3600)).await;
        }
    }

    pub async fn run_now(&self, name: &'static str) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.inner.run_with_deps(name).await
    }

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
    async fn run_with_deps(&self, name: &'static str) -> Result<(), Box<dyn Error + Send + Sync>> {
        let mut stack: Vec<(&'static str, bool)> = vec![(name, false)];
        let mut done: Vec<&'static str> = Vec::new();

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

fn find_cycle(jobs: &HashMap<&'static str, Arc<Job>>) -> Option<Vec<&'static str>> {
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
                Some(1) => {
                    let start = stack.iter().position(|&n| n == req.name).unwrap_or(0);
                    return Some(stack[start..].to_vec());
                }
                Some(2) => {}
                Some(0) => {
                    if let Some(cycle) = dfs(req.name, jobs, state, stack) {
                        return Some(cycle);
                    }
                }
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
        assert_eq!(*log.lock().unwrap(), vec!["B", "A"]);
    }

    #[tokio::test]
    async fn stale_dependency_is_rerun() {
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
        sched.run_now("A").await.unwrap();
        assert_eq!(*log.lock().unwrap(), vec!["B", "B", "A"]);
    }

    #[tokio::test]
    async fn failed_dependency_blocks_dependent() {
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
        assert!(log.lock().unwrap().is_empty());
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
        sched
            .register(job(
                "A",
                60,
                vec![req("B", 30)],
                logging_body(log.clone(), "A"),
            ))
            .unwrap();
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
        assert!(sched.run_now("A").await.is_err());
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
        assert!(sched.run_now("A").await.is_err());
        assert!(log.lock().unwrap().is_empty());
    }
}
