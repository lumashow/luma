//! How many tracks' analysis may run at once, and the one way to run a batch
//! under that bound.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::preprocessing::AnalysisGuard;

/// The one concurrency knob for background analysis, derived from installed
/// memory: reserve 4 GB for the OS and the app, ~3 GB per worker. It bounds two
/// things.
///
/// How many analysis workers run at once, across every track and batch
/// ([`worker_slots`]). Each step of a track is a Python process of its own
/// that loads torch and a model, and a track runs the steps of one layer side
/// by side, so a bound on tracks alone lets several times this many start.
/// Past what the machine has, they fail by the dozen: out of memory, or on
/// Windows unable to load torch's libraries at all ("the paging file is too
/// small").
///
/// How many tracks are in flight. Each holds a SQLite connection while it
/// writes its artifacts, so a batch wider than the pool starves it and the
/// writes fail with `pool timed out` rather than doing less work more slowly.
/// Each branch beside the DAG (the waveforms) takes its own permits, so a
/// batch has up to twice this many tracks in flight; the cap of 6 keeps that
/// inside the app pool's 16 connections. One shared bound would queue the
/// cheap waveform jobs behind stem separation.
///
/// Memoized, so the number cannot differ between two branches of the same
/// import and the line is logged once.
pub fn analysis_worker_count() -> usize {
    static WORKERS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *WORKERS.get_or_init(|| {
        let ram_gb = crate::usage::ram_gb();
        let workers = ((i64::from(ram_gb) - 4) / 3).clamp(1, 6) as usize;
        log::info!("[background_analysis] {ram_gb} GB RAM → {workers} parallel workers");
        workers
    })
}

/// The slots analysis workers run in: [`analysis_worker_count`] of them for
/// the whole process. A worker holds one while its process runs; a worker that
/// ran out of memory runs again in all of them, alone.
pub struct WorkerSlots {
    permits: Arc<Semaphore>,
    count: u32,
}

impl WorkerSlots {
    #[must_use]
    pub fn new(count: usize) -> Self {
        let count = count.clamp(1, Semaphore::MAX_PERMITS);
        Self {
            permits: Arc::new(Semaphore::new(count)),
            count: u32::try_from(count).unwrap_or(u32::MAX),
        }
    }

    /// Wait for a slot: one, or with `alone` all of them, so nothing else
    /// runs beside it. Waiters are served in order, so a worker waiting to run
    /// alone is not overtaken by ones that need a single slot.
    pub async fn take(&self, alone: bool) -> OwnedSemaphorePermit {
        let wanted = if alone { self.count } else { 1 };
        Arc::clone(&self.permits)
            .acquire_many_owned(wanted)
            .await
            .expect("the slots' semaphore is never closed")
    }
}

/// This process's [`WorkerSlots`].
pub fn worker_slots() -> &'static WorkerSlots {
    static SLOTS: std::sync::OnceLock<WorkerSlots> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| WorkerSlots::new(analysis_worker_count()))
}

/// Run one job per track with at most `limit` in flight, stopping early when
/// the analysis guard closes.
///
/// `limit` is a *resource* bound, not a tuning preference — see
/// [`analysis_worker_count`]. A permit is held for the whole job, including the
/// database reads it opens with, so nothing in a batch can be wider than the
/// number of tracks the pool can serve.
pub async fn run_bounded_track_jobs<Job, Fut>(
    track_ids: &[String],
    analysis: &AnalysisGuard,
    limit: usize,
    job: Job,
) where
    Job: Fn(String) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let permits = Arc::new(Semaphore::new(limit.max(1)));
    let mut jobs = tokio::task::JoinSet::new();
    for track_id in track_ids {
        if analysis.checkpoint().is_err() {
            break;
        }
        let permits = Arc::clone(&permits);
        let job = job(track_id.clone());
        jobs.spawn(async move {
            let Ok(_permit) = permits.acquire().await else {
                return;
            };
            job.await;
        });
    }
    while let Some(result) = jobs.join_next().await {
        if let Err(error) = result {
            log::error!("[preprocessing] track job panicked: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    use futures_util::poll;

    use super::{run_bounded_track_jobs, WorkerSlots};
    use crate::preprocessing::AnalysisTaskGroup;

    /// A worker that runs alone waits for every running one to end, and the
    /// workers that come after it wait for it to end in turn.
    #[tokio::test]
    async fn a_worker_runs_alone_after_the_running_ones_and_before_later_ones() {
        let slots = WorkerSlots::new(2);
        let running = slots.take(false).await;

        let alone = slots.take(true);
        tokio::pin!(alone);
        assert!(poll!(&mut alone).is_pending(), "it ran beside a worker");
        let later = slots.take(false);
        tokio::pin!(later);
        assert!(
            poll!(&mut later).is_pending(),
            "a later worker took the free slot ahead of the one waiting to run alone"
        );

        drop(running);
        let std::task::Poll::Ready(alone) = poll!(&mut alone) else {
            panic!("it still waited once nothing else ran");
        };
        assert!(poll!(&mut later).is_pending(), "a worker ran beside it");
        drop(alone);
        assert!(poll!(&mut later).is_ready());
    }

    /// An import batch is routinely much larger than the SQLite pool. The bound
    /// is what keeps every job's connection acquire inside the pool's budget —
    /// unbounded, a batch this size fails with `pool timed out`.
    #[tokio::test]
    async fn a_batch_wider_than_the_pool_never_starves_it() {
        const POOL: u32 = 2;
        const TRACKS: usize = 32;

        let pool = SqlitePoolOptions::new()
            .max_connections(POOL)
            .acquire_timeout(Duration::from_millis(250))
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(":memory:")
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        let group = AnalysisTaskGroup::new();
        let analysis = group.lease(group.current_epoch().unwrap()).unwrap().guard();

        let track_ids: Vec<String> = (0..TRACKS).map(|i| i.to_string()).collect();
        let ran = Arc::new(AtomicUsize::new(0));
        let starved = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        run_bounded_track_jobs(&track_ids, &analysis, POOL as usize, |_track_id| {
            let pool = pool.clone();
            let ran = Arc::clone(&ran);
            let starved = Arc::clone(&starved);
            let in_flight = Arc::clone(&in_flight);
            let peak = Arc::clone(&peak);
            async move {
                let live = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(live, Ordering::SeqCst);
                match pool.acquire().await {
                    Ok(connection) => {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        drop(connection);
                    }
                    Err(_) => {
                        starved.fetch_add(1, Ordering::SeqCst);
                    }
                }
                in_flight.fetch_sub(1, Ordering::SeqCst);
                ran.fetch_add(1, Ordering::SeqCst);
            }
        })
        .await;

        assert_eq!(starved.load(Ordering::SeqCst), 0, "pool acquire timed out");
        assert_eq!(ran.load(Ordering::SeqCst), TRACKS, "every track must run");
        assert!(
            peak.load(Ordering::SeqCst) <= POOL as usize,
            "bound was exceeded: {} in flight",
            peak.load(Ordering::SeqCst)
        );
    }
}
