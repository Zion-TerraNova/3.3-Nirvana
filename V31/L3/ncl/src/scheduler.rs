use std::collections::HashMap;
use uuid::Uuid;

use chrono::{DateTime, Utc};

use crate::error::{NclError, NclResult};
use crate::reputation::ReputationRegistry;
use crate::types::{NclJob, NclJobStatus, NclWorker};

/// Job scheduler — assigns queued jobs to available workers.
///
/// ## Scheduling policy
/// 1. **Priority-first**: higher-priority jobs are dispatched before lower-priority
///    jobs (ties broken by FIFO — oldest first).
/// 2. **Consciousness gate**: only workers that meet `job.min_consciousness`
///    are considered.
/// 3. **Reputation-weighted**: among eligible workers, the one with the
///    highest reputation score wins.
///
/// The queue, worker registry and retained terminal history are separately
/// bounded. Terminal jobs are automatically purged oldest-first so repeated
/// submit/complete cycles cannot grow the scheduler map without limit.
pub struct JobScheduler {
    jobs: HashMap<Uuid, NclJob>,
    workers: HashMap<String, NclWorker>,
    max_queue_size: usize,
    max_workers: usize,
    max_terminal_jobs: usize,
    /// Optional shared reputation registry (set via `with_reputation`)
    reputation: Option<ReputationRegistry>,
}

impl JobScheduler {
    pub fn new(max_queue_size: usize) -> Self {
        Self::with_limits(max_queue_size, max_queue_size, max_queue_size)
    }

    /// Construct a scheduler with explicit registry/history limits.
    pub fn with_limits(
        max_queue_size: usize,
        max_workers: usize,
        max_terminal_jobs: usize,
    ) -> Self {
        Self {
            jobs: HashMap::new(),
            workers: HashMap::new(),
            max_queue_size,
            max_workers,
            max_terminal_jobs,
            reputation: None,
        }
    }

    /// Attach a reputation registry for reputation-weighted scheduling.
    pub fn with_reputation(mut self, reg: ReputationRegistry) -> Self {
        self.reputation = Some(reg);
        self
    }

    /// Submit a new job to the queue.
    pub fn submit_job(&mut self, job: NclJob) -> NclResult<Uuid> {
        if job.status != NclJobStatus::Queued || job.worker_id.is_some() {
            return Err(NclError::InvalidInput(
                "submitted jobs must be queued and unassigned".into(),
            ));
        }
        if self.jobs.contains_key(&job.id) {
            return Err(NclError::IdempotencyConflict {
                job_id: job.id.to_string(),
                message: "job id already exists".into(),
            });
        }

        self.reconcile_timeouts_at(Utc::now());
        let queued = self.queued_count();
        if queued >= self.max_queue_size {
            return Err(NclError::QueueFull {
                current: queued,
                max: self.max_queue_size,
            });
        }
        let id = job.id;
        self.jobs.insert(id, job);
        Ok(id)
    }

    /// Register a compute worker (legacy infallible wrapper).
    ///
    /// Prefer [`Self::try_register_worker`] for request-driven code. This
    /// wrapper preserves the original API and panics if the registry cap is
    /// exceeded, because the old signature had no way to report that error.
    pub fn register_worker(&mut self, worker: NclWorker) {
        if let Err(error) = self.try_register_worker(worker) {
            panic!("worker registration failed: {error}");
        }
    }

    /// Register a compute worker with explicit capacity/error handling.
    ///
    /// Re-registration preserves trusted cumulative counters, but active jobs
    /// are always recomputed from actual assignments. Expired assignments are
    /// failed first, which releases capacity after a worker restart.
    ///
    /// TODO(BUG-022): worker identity/capabilities are still self-asserted.
    /// This registry update is not worker authentication; signed identity and
    /// capability proofs require a separate design before public exposure.
    pub fn try_register_worker(&mut self, mut worker: NclWorker) -> NclResult<()> {
        self.reconcile_timeouts_at(Utc::now());

        let previous = self.workers.get(&worker.id).cloned();
        if previous.is_none() && self.workers.len() >= self.max_workers {
            return Err(NclError::WorkerCapacityFull {
                current: self.workers.len(),
                max: self.max_workers,
            });
        }

        // A single worker cannot create an unbounded active-job registry even
        // when the request supplies usize::MAX. Zero remains a valid way to
        // register a worker that currently accepts no jobs.
        worker.max_concurrent = worker.max_concurrent.min(self.max_queue_size.max(1));
        worker.active_jobs = self
            .jobs
            .values()
            .filter(|job| job.is_active() && job.worker_id.as_deref() == Some(worker.id.as_str()))
            .count();

        if let Some(previous) = previous {
            worker.total_completed = previous.total_completed;
            worker.total_earned = previous.total_earned;
        } else {
            // Counters in a registration payload are not authoritative.
            worker.total_completed = 0;
            worker.total_earned = 0;
        }

        self.workers.insert(worker.id.clone(), worker);
        self.purge_terminal_overflow();
        Ok(())
    }

    /// Try to assign the next queued job to an available worker.
    ///
    /// Selection:
    /// - Among queued jobs, pick the one with **highest priority** (then oldest).
    /// - Among eligible workers, pick the one with **highest reputation score**
    ///   (falls back to first available when no registry is attached).
    pub fn try_assign_next(&mut self) -> NclResult<Option<(Uuid, String)>> {
        let now = Utc::now();
        self.reconcile_timeouts_at(now);

        // Find the best queued job (priority-first, then oldest)
        let best_job = self
            .jobs
            .values()
            .filter(|job| job.status == NclJobStatus::Queued)
            .max_by(|a, b| {
                a.priority
                    .cmp(&b.priority)
                    .then(b.created_at.cmp(&a.created_at)) // older first on tie
            });

        let (job_id, backend, min_consciousness) = match best_job {
            Some(job) => (job.id, job.backend, job.min_consciousness),
            None => return Ok(None),
        };

        // Collect eligible workers
        let eligible: Vec<&NclWorker> = self
            .workers
            .values()
            .filter(|worker| {
                worker.has_capacity()
                    && worker.supports_backend(backend)
                    && worker.meets_consciousness(min_consciousness)
            })
            .collect();

        if eligible.is_empty() {
            return Err(NclError::NoWorkerAvailable(backend.to_string()));
        }

        // Pick best worker by reputation (or fallback to first eligible)
        let worker_id: String = if let Some(rep) = &self.reputation {
            let ids: Vec<&str> = eligible.iter().map(|worker| worker.id.as_str()).collect();
            rep.best_worker(&ids)
                .unwrap_or(eligible[0].id.as_str())
                .to_string()
        } else {
            eligible[0].id.clone()
        };
        drop(eligible);

        self.assign_job(job_id, &worker_id, now)?;
        Ok(Some((job_id, worker_id)))
    }

    /// Claim the next queued job **for a specific worker** (pull model).
    ///
    /// Same job selection as [`Self::try_assign_next`] (highest priority,
    /// then oldest), but the worker is the caller instead of being picked by
    /// reputation — a miner polls for itself, so the queue must not hand the
    /// job to somebody else.
    ///
    /// Returns `Ok(None)` (not an error) when the queue is empty, when no
    /// queued job matches the worker's backends/consciousness, or when the
    /// worker is at capacity: a miner polls every few seconds and a 4xx on
    /// every empty poll would be noise, not a failure.
    ///
    /// TODO(BUG-022): the worker id in the pull path is self-asserted. The
    /// assignment check below is not authentication.
    pub fn claim_next_for(&mut self, worker_id: &str) -> NclResult<Option<NclJob>> {
        let now = Utc::now();
        self.reconcile_timeouts_at(now);
        let (backends, max_concurrent, active_jobs, consciousness_level, online) = {
            let worker = self
                .workers
                .get(worker_id)
                .ok_or_else(|| NclError::WorkerNotFound(worker_id.to_string()))?;
            (
                worker.backends.clone(),
                worker.max_concurrent,
                worker.active_jobs,
                worker.consciousness_level,
                worker.online,
            )
        };
        if !online || active_jobs >= max_concurrent {
            return Ok(None);
        }

        let candidate = self
            .jobs
            .values()
            .filter(|job| {
                job.status == NclJobStatus::Queued
                    && backends.contains(&job.backend)
                    && job.min_consciousness <= consciousness_level
            })
            .max_by(|a, b| {
                a.priority
                    .cmp(&b.priority)
                    .then(b.created_at.cmp(&a.created_at)) // older first on tie
            })
            .map(|job| job.id);

        let job_id = match candidate {
            Some(id) => id,
            None => return Ok(None),
        };

        self.assign_job(job_id, worker_id, now)?;
        Ok(self.jobs.get(&job_id).cloned())
    }

    /// Mark an assigned/running job as completed (trusted internal call).
    ///
    /// HTTP callers that supply a worker id must use
    /// [`Self::complete_job_for`] so the assignment can be checked.
    pub fn complete_job(&mut self, job_id: Uuid, output_hash: String) -> NclResult<()> {
        self.complete_job_inner(job_id, None, output_hash)
            .map(|_| ())
    }

    /// Complete a job on behalf of its assigned worker.
    ///
    /// Returns `true` only for the state-changing call. Repeating the same
    /// completion is an idempotent `Ok(false)`; a different output hash is a
    /// conflict. The worker-id comparison is assignment validation, not
    /// authentication (see TODO(BUG-022)).
    pub fn complete_job_for(
        &mut self,
        job_id: Uuid,
        worker_id: &str,
        output_hash: String,
    ) -> NclResult<bool> {
        self.complete_job_inner(job_id, Some(worker_id), output_hash)
    }

    fn complete_job_inner(
        &mut self,
        job_id: Uuid,
        expected_worker: Option<&str>,
        output_hash: String,
    ) -> NclResult<bool> {
        let (status, assigned_worker, reward, previous_output) = self
            .jobs
            .get(&job_id)
            .map(|job| {
                (
                    job.status,
                    job.worker_id.clone(),
                    job.reward_flowers,
                    job.output_hash.clone(),
                )
            })
            .ok_or_else(|| NclError::JobNotFound(job_id.to_string()))?;

        Self::validate_worker_assignment(job_id, assigned_worker.as_deref(), expected_worker)?;

        if status == NclJobStatus::Completed {
            if previous_output.as_deref() != Some(output_hash.as_str()) {
                return Err(NclError::IdempotencyConflict {
                    job_id: job_id.to_string(),
                    message: "completed job already has a different output hash".into(),
                });
            }
            return Ok(false);
        }
        if !status.is_active() {
            return Err(NclError::InvalidStateTransition {
                job_id: job_id.to_string(),
                current: status,
                target: NclJobStatus::Completed,
            });
        }

        let worker_id = assigned_worker.ok_or_else(|| {
            NclError::ExecutionFailed(format!("active job {job_id} has no assigned worker"))
        })?;
        let worker = self
            .workers
            .get(&worker_id)
            .ok_or_else(|| NclError::WorkerNotFound(worker_id.clone()))?;
        let active_jobs = worker.active_jobs.checked_sub(1).ok_or_else(|| {
            NclError::ArithmeticOverflow(format!(
                "worker {worker_id} active_jobs underflow while completing {job_id}"
            ))
        })?;
        let total_completed = worker.total_completed.checked_add(1).ok_or_else(|| {
            NclError::ArithmeticOverflow(format!("worker {worker_id} total_completed"))
        })?;
        let total_earned = worker.total_earned.checked_add(reward).ok_or_else(|| {
            NclError::ArithmeticOverflow(format!("worker {worker_id} total_earned"))
        })?;

        // All fallible checks happen before either record is mutated.
        let job = self
            .jobs
            .get_mut(&job_id)
            .ok_or_else(|| NclError::JobNotFound(job_id.to_string()))?;
        job.status = NclJobStatus::Completed;
        job.output_hash = Some(output_hash);
        job.completed_at = Some(Utc::now());

        let worker = self
            .workers
            .get_mut(&worker_id)
            .ok_or_else(|| NclError::WorkerNotFound(worker_id.clone()))?;
        worker.active_jobs = active_jobs;
        worker.total_completed = total_completed;
        worker.total_earned = total_earned;

        self.purge_terminal_overflow();
        Ok(true)
    }

    /// Mark an assigned/running job as failed (trusted internal call).
    pub fn fail_job(&mut self, job_id: Uuid, _reason: &str) -> NclResult<()> {
        self.fail_job_inner(job_id, None).map(|_| ())
    }

    /// Fail a job on behalf of its assigned worker.
    ///
    /// Returns `true` only for the state-changing call. Repeating a failure is
    /// an idempotent `Ok(false)`. The worker-id comparison is assignment
    /// validation, not authentication (see TODO(BUG-022)).
    pub fn fail_job_for(&mut self, job_id: Uuid, worker_id: &str) -> NclResult<bool> {
        self.fail_job_inner(job_id, Some(worker_id))
    }

    fn fail_job_inner(&mut self, job_id: Uuid, expected_worker: Option<&str>) -> NclResult<bool> {
        let (status, assigned_worker) = self
            .jobs
            .get(&job_id)
            .map(|job| (job.status, job.worker_id.clone()))
            .ok_or_else(|| NclError::JobNotFound(job_id.to_string()))?;

        Self::validate_worker_assignment(job_id, assigned_worker.as_deref(), expected_worker)?;

        if status == NclJobStatus::Failed {
            return Ok(false);
        }
        if !status.is_active() {
            return Err(NclError::InvalidStateTransition {
                job_id: job_id.to_string(),
                current: status,
                target: NclJobStatus::Failed,
            });
        }

        let worker_id = assigned_worker.ok_or_else(|| {
            NclError::ExecutionFailed(format!("active job {job_id} has no assigned worker"))
        })?;
        let worker = self
            .workers
            .get(&worker_id)
            .ok_or_else(|| NclError::WorkerNotFound(worker_id.clone()))?;
        let active_jobs = worker.active_jobs.checked_sub(1).ok_or_else(|| {
            NclError::ArithmeticOverflow(format!(
                "worker {worker_id} active_jobs underflow while failing {job_id}"
            ))
        })?;

        let job = self
            .jobs
            .get_mut(&job_id)
            .ok_or_else(|| NclError::JobNotFound(job_id.to_string()))?;
        job.status = NclJobStatus::Failed;
        job.completed_at = Some(Utc::now());

        let worker = self
            .workers
            .get_mut(&worker_id)
            .ok_or_else(|| NclError::WorkerNotFound(worker_id.clone()))?;
        worker.active_jobs = active_jobs;

        self.purge_terminal_overflow();
        Ok(true)
    }

    fn validate_worker_assignment(
        job_id: Uuid,
        assigned_worker: Option<&str>,
        expected_worker: Option<&str>,
    ) -> NclResult<()> {
        if let Some(expected_worker) = expected_worker {
            if assigned_worker != Some(expected_worker) {
                return Err(NclError::WorkerNotAssigned {
                    job_id: job_id.to_string(),
                    worker_id: expected_worker.to_string(),
                });
            }
        }
        Ok(())
    }

    fn assign_job(&mut self, job_id: Uuid, worker_id: &str, now: DateTime<Utc>) -> NclResult<()> {
        let worker = self
            .workers
            .get(worker_id)
            .ok_or_else(|| NclError::WorkerNotFound(worker_id.to_string()))?;
        if !worker.has_capacity() {
            return Err(NclError::ExecutionFailed(format!(
                "worker {worker_id} has no capacity"
            )));
        }
        let active_jobs = worker.active_jobs.checked_add(1).ok_or_else(|| {
            NclError::ArithmeticOverflow(format!("worker {worker_id} active_jobs"))
        })?;

        let job = self
            .jobs
            .get_mut(&job_id)
            .ok_or_else(|| NclError::JobNotFound(job_id.to_string()))?;
        if job.status != NclJobStatus::Queued {
            return Err(NclError::InvalidStateTransition {
                job_id: job_id.to_string(),
                current: job.status,
                target: NclJobStatus::Assigned,
            });
        }
        job.status = NclJobStatus::Assigned;
        job.worker_id = Some(worker_id.to_string());
        job.assigned_at = Some(now);

        let worker = self
            .workers
            .get_mut(worker_id)
            .ok_or_else(|| NclError::WorkerNotFound(worker_id.to_string()))?;
        worker.active_jobs = active_jobs;
        Ok(())
    }

    /// Fail expired active jobs and recompute every worker's active count from
    /// the job table. Returns snapshots of the affected jobs for persistence,
    /// including jobs immediately removed by the terminal-history cap.
    pub fn reconcile_timeouts(&mut self) -> Vec<NclJob> {
        self.reconcile_timeouts_at(Utc::now())
    }

    fn reconcile_timeouts_at(&mut self, now: DateTime<Utc>) -> Vec<NclJob> {
        let mut expired = Vec::new();
        for job in self.jobs.values_mut() {
            if job.is_active() && Self::timeout_exceeded(job, now) {
                job.status = NclJobStatus::Failed;
                job.completed_at = Some(now);
                expired.push(job.clone());
            }
        }

        // The job table is authoritative. This repairs both stale positive
        // counts after restarts and stale zero/undercounts after drift.
        for worker in self.workers.values_mut() {
            worker.active_jobs = self
                .jobs
                .values()
                .filter(|job| {
                    job.is_active() && job.worker_id.as_deref() == Some(worker.id.as_str())
                })
                .count();
        }

        self.purge_terminal_overflow();
        expired
    }

    fn timeout_exceeded(job: &NclJob, now: DateTime<Utc>) -> bool {
        // i128 comfortably holds a chrono millisecond timestamp plus any u64
        // timeout, so this comparison cannot overflow or truncate timeout_ms.
        let started_ms = i128::from(job.assigned_at.unwrap_or(job.created_at).timestamp_millis());
        let deadline_ms = started_ms + i128::from(job.timeout_ms);
        i128::from(now.timestamp_millis()) >= deadline_ms
    }

    /// Purge oldest terminal jobs until the retained history is within its cap.
    pub fn purge_terminal_overflow(&mut self) -> usize {
        let mut terminal: Vec<(i64, Uuid)> = self
            .jobs
            .values()
            .filter(|job| job.is_terminal())
            .map(|job| (job.created_at.timestamp_millis(), job.id))
            .collect();
        terminal.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

        let excess = terminal.len().saturating_sub(self.max_terminal_jobs);
        for (_, id) in terminal.into_iter().take(excess) {
            self.jobs.remove(&id);
        }
        excess
    }

    /// Cancel a queued job (cannot cancel assigned/running jobs).
    pub fn cancel_job(&mut self, job_id: Uuid) -> NclResult<()> {
        {
            let job = self
                .jobs
                .get_mut(&job_id)
                .ok_or_else(|| NclError::JobNotFound(job_id.to_string()))?;
            if job.status != NclJobStatus::Queued {
                return Err(NclError::ExecutionFailed(
                    "Cannot cancel a job that is not queued".into(),
                ));
            }
            job.status = NclJobStatus::Cancelled;
            job.completed_at = Some(Utc::now());
        }
        self.purge_terminal_overflow();
        Ok(())
    }

    // ─── Stats ──────────────────────────────────────────────────────────────

    pub fn get_job(&self, id: &Uuid) -> Option<&NclJob> {
        self.jobs.get(id)
    }

    #[cfg(test)]
    pub(crate) fn get_job_mut_for_test(&mut self, id: &Uuid) -> Option<&mut NclJob> {
        self.jobs.get_mut(id)
    }

    /// Registered worker by id (used by re-registration to keep its counters).
    pub fn worker(&self, id: &str) -> Option<&NclWorker> {
        self.workers.get(id)
    }

    pub fn queued_count(&self) -> usize {
        self.jobs
            .values()
            .filter(|job| job.status == NclJobStatus::Queued)
            .count()
    }

    pub fn active_count(&self) -> usize {
        self.jobs.values().filter(|job| job.is_active()).count()
    }

    pub fn terminal_count(&self) -> usize {
        self.jobs.values().filter(|job| job.is_terminal()).count()
    }

    pub fn retained_job_count(&self) -> usize {
        self.jobs.len()
    }

    pub fn max_terminal_jobs(&self) -> usize {
        self.max_terminal_jobs
    }

    pub fn worker_count(&self) -> usize {
        self.workers.len()
    }

    pub fn online_workers(&self) -> usize {
        self.workers.values().filter(|worker| worker.online).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ComputeBackend;
    use chrono::Duration;

    fn test_job(backend: ComputeBackend) -> NclJob {
        NclJob::new(
            "test-model".into(),
            backend,
            "input".into(),
            "zion1user".into(),
            100_000,
            30_000,
        )
    }

    fn test_worker(id: &str, backends: Vec<ComputeBackend>) -> NclWorker {
        NclWorker::new(id.into(), "addr".into(), backends)
    }

    // ── pull model: worker si bere job sám (Miner↔NCL spike) ──────────
    #[test]
    fn test_claim_next_for_gives_caller_the_highest_priority_job() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::Custom]))
            .unwrap();

        let low = test_job(ComputeBackend::Custom).with_priority(2);
        let high = test_job(ComputeBackend::Custom).with_priority(9);
        let low_id = sched.submit_job(low).unwrap();
        let high_id = sched.submit_job(high).unwrap();

        let claimed = sched.claim_next_for("w1").unwrap().expect("job claimed");
        assert_eq!(claimed.id, high_id, "priority 9 musí jít první");
        assert_eq!(claimed.status, NclJobStatus::Assigned);
        assert_eq!(claimed.worker_id.as_deref(), Some("w1"));
        assert!(claimed.assigned_at.is_some());

        let second = sched.claim_next_for("w1").unwrap().expect("second job");
        assert_eq!(second.id, low_id);
        assert!(
            sched.claim_next_for("w1").unwrap().is_none(),
            "fronta je prázdná"
        );
    }

    #[test]
    fn test_claim_next_for_respects_backend_and_capacity() {
        let mut sched = JobScheduler::new(100);
        let mut worker = test_worker("gpu", vec![ComputeBackend::TfLite]);
        worker.max_concurrent = 1;
        sched.try_register_worker(worker).unwrap();

        // Jiný backend se nevydá.
        sched.submit_job(test_job(ComputeBackend::Custom)).unwrap();
        assert!(sched.claim_next_for("gpu").unwrap().is_none());

        let matching = sched.submit_job(test_job(ComputeBackend::TfLite)).unwrap();
        assert_eq!(sched.claim_next_for("gpu").unwrap().unwrap().id, matching);

        // Na kapacitě (1) už nic dalšího.
        sched.submit_job(test_job(ComputeBackend::TfLite)).unwrap();
        assert!(sched.claim_next_for("gpu").unwrap().is_none());
    }

    #[test]
    fn test_claim_next_for_honours_min_consciousness() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::Custom]))
            .unwrap();
        sched
            .submit_job(test_job(ComputeBackend::Custom).with_min_consciousness(5))
            .unwrap();
        assert!(sched.claim_next_for("w1").unwrap().is_none());
    }

    #[test]
    fn test_claim_next_for_unknown_worker_is_error() {
        let mut sched = JobScheduler::new(100);
        assert!(matches!(
            sched.claim_next_for("neznámý"),
            Err(NclError::WorkerNotFound(_))
        ));
    }

    #[test]
    fn test_submit_job() {
        let mut sched = JobScheduler::new(100);
        let job = test_job(ComputeBackend::OnnxRuntime);
        let id = sched.submit_job(job).unwrap();
        assert_eq!(sched.queued_count(), 1);
        assert!(sched.get_job(&id).is_some());
    }

    #[test]
    fn test_submit_rejects_non_queued_or_assigned_jobs() {
        let mut sched = JobScheduler::new(100);
        let mut completed = test_job(ComputeBackend::OnnxRuntime);
        completed.status = NclJobStatus::Completed;
        assert!(matches!(
            sched.submit_job(completed),
            Err(NclError::InvalidInput(_))
        ));

        let mut assigned = test_job(ComputeBackend::OnnxRuntime);
        assigned.worker_id = Some("w1".into());
        assert!(matches!(
            sched.submit_job(assigned),
            Err(NclError::InvalidInput(_))
        ));
    }

    #[test]
    fn test_queue_full() {
        let mut sched = JobScheduler::new(1);
        sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .unwrap();
        assert!(sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .is_err());
    }

    #[test]
    fn test_assign_job() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .unwrap();

        let result = sched.try_assign_next().unwrap();
        assert!(result.is_some());
        let (_job_id, worker_id) = result.unwrap();
        assert_eq!(worker_id, "w1");
        assert_eq!(sched.queued_count(), 0);
        assert_eq!(sched.active_count(), 1);
    }

    #[test]
    fn test_no_worker_available() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::Wasm]))
            .unwrap();
        sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .unwrap();

        let result = sched.try_assign_next();
        assert!(result.is_err()); // No ONNX worker
    }

    #[test]
    fn test_complete_job() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        let job = test_job(ComputeBackend::OnnxRuntime);
        let id = sched.submit_job(job).unwrap();
        sched.try_assign_next().unwrap();

        sched.complete_job(id, "output_hash".into()).unwrap();
        let job = sched.get_job(&id).unwrap();
        assert_eq!(job.status, NclJobStatus::Completed);
        assert_eq!(job.output_hash.as_deref(), Some("output_hash"));
    }

    #[test]
    fn test_complete_and_fail_reject_queued_jobs() {
        let mut sched = JobScheduler::new(100);
        let id = sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .unwrap();

        assert!(matches!(
            sched.complete_job(id, "out".into()),
            Err(NclError::InvalidStateTransition { .. })
        ));
        assert!(matches!(
            sched.fail_job(id, "OOM"),
            Err(NclError::InvalidStateTransition { .. })
        ));
        assert_eq!(sched.get_job(&id).unwrap().status, NclJobStatus::Queued);
    }

    #[test]
    fn test_complete_is_idempotent_and_assignment_checked() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        sched
            .try_register_worker(test_worker("w2", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        let id = sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .unwrap();
        let (_, assigned_worker) = sched.try_assign_next().unwrap().unwrap();
        let other_worker = if assigned_worker == "w1" { "w2" } else { "w1" };

        assert!(matches!(
            sched.complete_job_for(id, other_worker, "out".into()),
            Err(NclError::WorkerNotAssigned { .. })
        ));
        assert_eq!(sched.get_job(&id).unwrap().status, NclJobStatus::Assigned);

        assert!(sched
            .complete_job_for(id, &assigned_worker, "out".into())
            .unwrap());
        assert!(!sched
            .complete_job_for(id, &assigned_worker, "out".into())
            .unwrap());
        assert!(matches!(
            sched.complete_job_for(id, &assigned_worker, "different".into()),
            Err(NclError::IdempotencyConflict { .. })
        ));
        assert!(matches!(
            sched.fail_job_for(id, &assigned_worker),
            Err(NclError::InvalidStateTransition { .. })
        ));

        let worker = sched.worker(&assigned_worker).unwrap();
        assert_eq!(worker.active_jobs, 0);
        assert_eq!(worker.total_completed, 1);
        assert_eq!(worker.total_earned, 100_000);
        assert_eq!(
            sched.get_job(&id).unwrap().output_hash.as_deref(),
            Some("out")
        );
    }

    #[test]
    fn test_fail_is_idempotent_and_assignment_checked() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        sched
            .try_register_worker(test_worker("w2", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        let id = sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .unwrap();
        let (_, assigned_worker) = sched.try_assign_next().unwrap().unwrap();
        let other_worker = if assigned_worker == "w1" { "w2" } else { "w1" };

        assert!(matches!(
            sched.fail_job_for(id, other_worker),
            Err(NclError::WorkerNotAssigned { .. })
        ));
        assert_eq!(sched.worker(&assigned_worker).unwrap().active_jobs, 1);
        assert!(sched.fail_job_for(id, &assigned_worker).unwrap());
        assert!(!sched.fail_job_for(id, &assigned_worker).unwrap());
        assert_eq!(sched.worker(&assigned_worker).unwrap().active_jobs, 0);
        assert_eq!(sched.get_job(&id).unwrap().status, NclJobStatus::Failed);
    }

    #[test]
    fn test_fail_job() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        let job = test_job(ComputeBackend::OnnxRuntime);
        let id = sched.submit_job(job).unwrap();
        sched.try_assign_next().unwrap();

        sched.fail_job(id, "OOM").unwrap();
        let job = sched.get_job(&id).unwrap();
        assert_eq!(job.status, NclJobStatus::Failed);
    }

    #[test]
    fn test_worker_stats_after_completion() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        let job = test_job(ComputeBackend::OnnxRuntime);
        let id = sched.submit_job(job).unwrap();
        sched.try_assign_next().unwrap();
        sched.complete_job(id, "out".into()).unwrap();

        assert_eq!(sched.online_workers(), 1);
        assert_eq!(sched.worker("w1").unwrap().active_jobs, 0);
        assert_eq!(sched.worker("w1").unwrap().total_completed, 1);
        assert_eq!(sched.worker("w1").unwrap().total_earned, 100_000);
    }

    #[test]
    fn test_completion_counter_overflow_does_not_mutate_job_or_worker() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        let id = sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .unwrap();
        sched.try_assign_next().unwrap();
        sched.workers.get_mut("w1").unwrap().total_completed = u64::MAX;

        assert!(matches!(
            sched.complete_job(id, "out".into()),
            Err(NclError::ArithmeticOverflow(_))
        ));
        assert_eq!(sched.get_job(&id).unwrap().status, NclJobStatus::Assigned);
        assert_eq!(sched.worker("w1").unwrap().active_jobs, 1);
        assert_eq!(sched.worker("w1").unwrap().total_completed, u64::MAX);
        assert_eq!(sched.worker("w1").unwrap().total_earned, 0);
    }

    #[test]
    fn test_completion_reward_overflow_does_not_mutate_job_or_worker() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        let id = sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .unwrap();
        sched.try_assign_next().unwrap();
        sched.workers.get_mut("w1").unwrap().total_earned = u64::MAX;

        assert!(matches!(
            sched.complete_job(id, "out".into()),
            Err(NclError::ArithmeticOverflow(_))
        ));
        assert_eq!(sched.get_job(&id).unwrap().status, NclJobStatus::Assigned);
        assert_eq!(sched.worker("w1").unwrap().active_jobs, 1);
        assert_eq!(sched.worker("w1").unwrap().total_completed, 0);
        assert_eq!(sched.worker("w1").unwrap().total_earned, u64::MAX);
    }

    #[test]
    fn test_active_jobs_capacity_and_decrement_are_checked() {
        let mut sched = JobScheduler::new(100);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::OnnxRuntime]))
            .unwrap();
        let id = sched
            .submit_job(test_job(ComputeBackend::OnnxRuntime))
            .unwrap();
        {
            let worker = sched.workers.get_mut("w1").unwrap();
            worker.max_concurrent = usize::MAX;
            worker.active_jobs = usize::MAX;
        }
        assert!(matches!(
            sched.assign_job(id, "w1", Utc::now()),
            Err(NclError::ExecutionFailed(_))
        ));
        assert_eq!(sched.get_job(&id).unwrap().status, NclJobStatus::Queued);

        sched.workers.get_mut("w1").unwrap().active_jobs = 1;
        sched.assign_job(id, "w1", Utc::now()).unwrap();
        sched.workers.get_mut("w1").unwrap().active_jobs = 0;
        assert!(matches!(
            sched.fail_job(id, "OOM"),
            Err(NclError::ArithmeticOverflow(_))
        ));
        assert_eq!(sched.get_job(&id).unwrap().status, NclJobStatus::Assigned);
    }

    #[test]
    fn test_terminal_history_is_bounded_across_submit_complete_cycles() {
        let mut sched = JobScheduler::new(2);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::Custom]))
            .unwrap();

        for _ in 0..10 {
            let id = sched.submit_job(test_job(ComputeBackend::Custom)).unwrap();
            sched.claim_next_for("w1").unwrap().unwrap();
            sched.complete_job(id, "out".into()).unwrap();
            assert!(sched.terminal_count() <= 2);
            assert!(sched.retained_job_count() <= 2);
        }
        assert_eq!(sched.queued_count(), 0);
        assert_eq!(sched.active_count(), 0);
        assert_eq!(sched.terminal_count(), 2);
    }

    #[test]
    fn test_worker_registry_is_capped_but_reregistration_is_allowed() {
        let mut sched = JobScheduler::new(1);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::Custom]))
            .unwrap();
        assert!(matches!(
            sched.try_register_worker(test_worker("w2", vec![ComputeBackend::Custom])),
            Err(NclError::WorkerCapacityFull { .. })
        ));
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::Custom]))
            .unwrap();
        assert_eq!(sched.worker_count(), 1);
    }

    #[test]
    fn test_worker_concurrency_is_capped() {
        let mut sched = JobScheduler::new(2);
        let mut worker = test_worker("w1", vec![ComputeBackend::Custom]);
        worker.max_concurrent = usize::MAX;
        sched.try_register_worker(worker).unwrap();
        assert_eq!(sched.worker("w1").unwrap().max_concurrent, 2);
    }

    #[test]
    fn test_reregistration_expires_timed_out_jobs_and_reconciles_active_count() {
        let mut sched = JobScheduler::new(10);
        let mut worker = test_worker("w1", vec![ComputeBackend::Custom]);
        worker.max_concurrent = 1;
        sched.try_register_worker(worker).unwrap();
        let id = sched.submit_job(test_job(ComputeBackend::Custom)).unwrap();
        sched.claim_next_for("w1").unwrap().unwrap();
        {
            let job = sched.jobs.get_mut(&id).unwrap();
            job.assigned_at = Some(Utc::now() - Duration::seconds(2));
            job.timeout_ms = 1_000;
        }
        sched.workers.get_mut("w1").unwrap().total_completed = 7;
        sched.workers.get_mut("w1").unwrap().total_earned = 1234;

        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::Custom]))
            .unwrap();

        assert_eq!(sched.get_job(&id).unwrap().status, NclJobStatus::Failed);
        let worker = sched.worker("w1").unwrap();
        assert_eq!(worker.active_jobs, 0);
        assert_eq!(worker.total_completed, 7);
        assert_eq!(worker.total_earned, 1234);
    }

    #[test]
    fn test_legacy_job_without_assigned_at_uses_created_at_for_timeout() {
        let mut sched = JobScheduler::new(10);
        sched
            .try_register_worker(test_worker("w1", vec![ComputeBackend::Custom]))
            .unwrap();
        let id = sched.submit_job(test_job(ComputeBackend::Custom)).unwrap();
        sched.claim_next_for("w1").unwrap().unwrap();
        {
            let job = sched.jobs.get_mut(&id).unwrap();
            job.assigned_at = None;
            job.created_at = Utc::now() - Duration::seconds(60);
            job.timeout_ms = 30_000;
        }

        let expired = sched.reconcile_timeouts();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, id);
        assert_eq!(expired[0].status, NclJobStatus::Failed);
        assert_eq!(sched.worker("w1").unwrap().active_jobs, 0);
    }
}
