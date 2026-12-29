//! The stuck-main-thread self-sampler (macOS only; `WOW_STALL_SAMPLE=0` disables it): a watchdog
//! thread sees the main-thread heartbeat go stale and runs `/usr/bin/sample` on our own PID, so a
//! stall or teardown hang diagnoses itself on any run. Samples land in
//! `benilla-config/Diagnostics/` and the path prints on stderr, since the tracing subscriber may
//! be gone during teardown.
//!
//! In-frame sampling is skipped while an audio device is open: `sample` suspends every thread,
//! the audio IO thread included, and each suspension is a crackle. `WOW_STALL_SAMPLE=force`
//! samples anyway.
//!
//! After a teardown sample, an [`EXIT_KILL_MS`] backstop `libc::_exit`s the wedged process with
//! the code [`AppExit`] asked for; `_exit` skips the atexit teardown the hang may own. The
//! watchdog and its backstop always run; the sample file is written only where
//! `benilla-config/` exists, never under `$WOW_CAPTURE`.
//!
//! Two injectors test it end to end: `WOW_STALL_INJECT=<at_secs>:<ms>` sleeps the main thread
//! mid-run, and `WOW_TEARDOWN_INJECT=<ms>` wedges World drop.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bevy::prelude::*;
use bevy::time::Real;

/// The monotonic epoch of every heartbeat, so a wall-clock step cannot fake a stall.
static START: OnceLock<Instant> = OnceLock::new();
/// Last main-thread heartbeat, ms since [`START`]; 0 until the first full frame, and the
/// watchdog stays quiet until then.
static HEARTBEAT_MS: AtomicU64 = AtomicU64::new(0);
/// Latched the frame `AppExit` is written: switches the watchdog to the teardown threshold
/// and arms the post-sample `_exit` backstop.
static EXITING: AtomicBool = AtomicBool::new(false);
/// The status `AppExit` asked for, so the backstop never turns a failed run into a passing one.
static EXIT_CODE: AtomicU8 = AtomicU8::new(0);

/// In-frame staleness that means a real stall (ms), above the ~250 ms loading-screen hitches.
const STALL_MS: u64 = 600;
/// In-frame sampling stays disarmed this long after launch, since startup legitimately stalls
/// past [`STALL_MS`]; teardown is unaffected.
const STARTUP_GRACE_MS: u64 = 15_000;
/// Post-`AppExit` staleness that means teardown is wedged (ms); with a 2 s sample it finishes
/// inside the probe's 5 s hard-exit backstop.
const EXIT_STALL_MS: u64 = 2_500;
/// Teardown backstop: still alive this long after `AppExit`, the process `_exit`s.
const EXIT_KILL_MS: u64 = 8_000;
/// Rate limit: at most this many samples per run, at least [`SAMPLE_GAP_MS`] apart.
const SAMPLE_CAP: u32 = 5;
const SAMPLE_GAP_MS: u64 = 20_000;

fn since_start_ms() -> u64 {
    START.get().map_or(0, |s| s.elapsed().as_millis() as u64)
}

/// `Last`-schedule heartbeat; latches [`EXITING`] the frame the app decides to quit.
fn beat(mut exits: MessageReader<AppExit>) {
    if let Some(exit) = exits.read().next() {
        if let AppExit::Error(code) = exit {
            EXIT_CODE.store(code.get(), Ordering::SeqCst);
        }
        EXITING.store(true, Ordering::SeqCst);
    }
    let now = since_start_ms().max(1);
    // This system is the only writer. The watchdog may miss the first beat
    // after a stall, so measure the exact Last-to-Last gap here.
    let prev = HEARTBEAT_MS.load(Ordering::Relaxed);
    HEARTBEAT_MS.store(now, Ordering::SeqCst);
    let gap = now.saturating_sub(prev);
    if prev >= STARTUP_GRACE_MS
        && gap >= STALL_MS
        && std::env::var_os("BENILLA_QA_SAMPLE_LOCK").is_some()
    {
        eprintln!("stall-resume: heartbeat={prev} resumed={now} gap_ms={gap}");
    }
}

pub(super) fn plugin(app: &mut App) {
    // Armed before the off-switch, so "same wedge, watchdog off" still wedges.
    arm_injectors(app);
    if std::env::var("WOW_STALL_SAMPLE").is_ok_and(|v| v == "0") {
        return;
    }
    // `None` on a hermetic capture, which still gets the watchdog. The folder is created only
    // when there is a sample to write.
    let dir = crate::local_state::diagnostics_dir();
    START
        .set(Instant::now())
        .expect("stall_sample plugin built twice");
    app.add_systems(Last, beat);
    std::thread::Builder::new()
        .name("stall-sample".into())
        .spawn(move || watchdog(dir))
        .expect("spawn stall-sample watchdog");
}

/// The injectors: a mid-run main-thread sleep, and a wedged World drop.
fn arm_injectors(app: &mut App) {
    if let Some((at, ms)) = std::env::var("WOW_STALL_INJECT")
        .ok()
        .and_then(|v| v.split_once(':').map(|(a, m)| (a.to_owned(), m.to_owned())))
        .and_then(|(a, m)| Some((a.parse::<f32>().ok()?, m.parse::<u64>().ok()?)))
    {
        app.insert_resource(StallInject {
            at,
            ms,
            fired: false,
        })
        .add_systems(Update, stall_inject);
    }
    if let Ok(ms) = std::env::var("WOW_TEARDOWN_INJECT") {
        if let Ok(ms) = ms.parse::<u64>() {
            app.insert_resource(TeardownWedge(ms));
        }
    }
    // The crash injector is armed by `PerfPlugin`, not here: this module is macOS-only.
}

/// Host counters include other processes. Compare successive snapshots to distinguish
/// paging during a missed heartbeat from a client spending the interval on CPU.
#[allow(deprecated)]
fn host_vm_pages() -> Option<(u64, u64, u64, u32)> {
    // SAFETY: the Mach ABI measures the output buffer in integer_t words. All fields
    // are integers, and we only report complete snapshots.
    unsafe {
        let mut info: libc::vm_statistics64 = std::mem::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let status = libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            (&raw mut info).cast(),
            &mut count,
        );
        if status != libc::KERN_SUCCESS || count != libc::HOST_VM_INFO64_COUNT {
            return None;
        }
        Some((
            info.swapins,
            info.swapouts,
            info.decompressions,
            info.compressor_page_count,
        ))
    }
}

#[cfg(test)]
#[test]
fn tbc_watchdog_reads_host_vm_counters() {
    let (ins, outs, _, _) = host_vm_pages().expect("first VM snapshot");
    let (next_ins, next_outs, _, _) = host_vm_pages().expect("second VM snapshot");
    assert!(next_ins >= ins && next_outs >= outs);
}

// Concurrent processes can be sampled repeatedly at one instruction even
// when unrelated workers are active. Preserve cumulative task counters on
// both sides of a stale heartbeat. Runnable time is a raw Darwin counter,
// not a wall-time duration or a direct measurement of scheduler delay.
fn task_progress() -> Option<(u64, u64, u64, u64, u64)> {
    let mut data = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: proc_pid_rusage writes the structure selected by its flavor
    // directly to the supplied pointer. Read it only on success.
    let info = unsafe {
        if libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            data.as_mut_ptr().cast(),
        ) != 0
        {
            return None;
        }
        data.assume_init()
    };
    Some((
        info.ri_runnable_time,
        info.ri_instructions,
        info.ri_pageins,
        info.ri_diskio_bytesread,
        info.ri_phys_footprint,
    ))
}

#[test]
fn tbc_watchdog_reads_process_progress() {
    let a = task_progress().expect("initial process counters");
    let b = task_progress().expect("second process counters");
    assert!(a.4 > 0 && b.4 > 0);
    assert!(b.0 >= a.0 && b.2 >= a.2 && b.3 >= a.3);
}

// The first stale poll is already at least 600 ms late. Up to two polls
// at 500 ms intervals can fall inside that delay. Keep the preceding one too.
// Only the QA watchdog takes these snapshots, never a game or render thread.
struct Baseline {
    progress: Option<(u64, u64, u64, u64, u64)>,
    at: u64,
    usage: Option<(f64, (u64, u64))>,
    ticks: Option<(u64, u64)>,
    pages: Option<(u64, u64, u64, u32)>,
}

fn refresh_baseline(now: u64, last: u64, age: u64, gap: u64) -> bool {
    now.saturating_sub(last) >= 500 && age < STALL_MS && gap <= STALL_MS
}

fn take_before(
    samples: &mut std::collections::VecDeque<Baseline>,
    heartbeat: u64,
) -> Option<Baseline> {
    samples.drain(..).rev().find(|s| s.at <= heartbeat)
}

#[test]
fn tbc_watchdog_baseline_must_precede_last_heartbeat() {
    let mut polls = [20760, 20875, 21380]
        .map(|at| Baseline {
            at,
            progress: None,
            usage: None,
            ticks: None,
            pages: None,
        })
        .into_iter()
        .collect();
    assert_eq!(take_before(&mut polls, 20874).unwrap().at, 20760);
    assert!(take_before(&mut polls, 22000).is_none());
}

#[test]
fn tbc_watchdog_keeps_pre_stall_baseline() {
    assert!(refresh_baseline(15500, 15000, 40, 106));
    assert!(!refresh_baseline(15999, 15500, 20, 105));
    assert!(!refresh_baseline(16500, 15500, STALL_MS, 102));
    // A heartbeat may have resumed just before the first poll after a pause.
    assert!(!refresh_baseline(74310, 15500, 1, 58810));
    assert!(refresh_baseline(74415, 15500, 10, 105));
}

// Compare only successive reports of the same missed beat. A resumed
// client may already be running catch-up work by the next watchdog poll.
type ThreadUsage = (usize, String, f64, f64);

fn busiest_threads(before: &[ThreadUsage], after: &[ThreadUsage]) -> Vec<(String, u64, u64)> {
    let mut active = Vec::new();
    for (id, name, user, sys) in after {
        if *id == 0 {
            continue;
        }
        let Some((_, _, u, s)) = before
            .iter()
            .find(|(old, label, _, _)| old == id && label == name)
        else {
            continue;
        };
        if user < u || sys < s {
            continue;
        }
        let ms = |delta: f64| (delta * 1000.).round() as u64;
        let (a, b) = (ms(user - u), ms(sys - s));
        if a + b > 0 {
            active.push((name.clone(), a, b));
        }
    }
    active.sort_by_key(|(_, u, s)| std::cmp::Reverse(u + s));
    active.truncate(5);
    active
}

#[test]
fn tbc_watchdog_thread_deltas_ignore_new_reset_and_missing_threads() {
    let row = |id, a, b| (id, format!("worker{id}"), a, b);
    let a = [
        row(0, 0., 0.),
        row(1, 1., 0.),
        row(2, 2., 1.),
        row(3, 1., 1.),
    ];
    let b = [
        row(0, 4., 1.),
        row(1, 1.1, 0.),
        row(2, 1., 3.),
        row(3, 1.01, 1.2),
        row(4, 5., 0.),
    ];
    assert_eq!(
        busiest_threads(&a, &b),
        [("worker3".into(), 10, 200), ("worker1".into(), 100, 0)]
    );
}

fn watchdog(dir: Option<std::path::PathBuf>) {
    let pid = std::process::id().to_string();
    let mode = std::env::var("WOW_STALL_SAMPLE").unwrap_or_default();
    let force = mode == "force";
    let heartbeat_only = mode == "heartbeat";
    let mut declined = false;
    let mut taken = 0u32;
    let mut last_sample_ms = 0u64;
    let mut sampled_beat = None;
    let mut exit_seen_ms = 0u64;
    let mut last_poll = since_start_ms();
    let mut next_report = 0;
    let mut baselines = std::collections::VecDeque::<Baseline>::with_capacity(3);
    let mut observed = 0;
    let mut prior_threads: Option<(u64, Vec<ThreadUsage>)> = None;
    let qa = std::env::var_os("BENILLA_QA_SAMPLE_LOCK").is_some();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let hb = HEARTBEAT_MS.load(Ordering::SeqCst);
        if hb == 0 {
            continue;
        }
        let now = since_start_ms();
        let exiting = EXITING.load(Ordering::SeqCst);
        // An unchanging main heartbeat with regular watchdog polls differs from a
        // scheduling gap affecting both threads. Keep this independent of sample,
        // including when a peer holds the lock or the sample quota is exhausted.
        if qa {
            let gap = now.saturating_sub(last_poll);
            last_poll = now;
            let age = now.saturating_sub(hb);
            if observed != hb {
                prior_threads = None;
                observed = hb;
                next_report = hb.saturating_add(STALL_MS);
            }
            if now >= STARTUP_GRACE_MS && (gap > STALL_MS || now >= next_report) {
                next_report = now.saturating_add(2000);
                if let Some(b) = take_before(&mut baselines, hb) {
                    eprintln!(
                        "stall-before: at={} report_at={now} interval_ms={} process_cpu_s_faults={:?} host_busy_total={:?} host_pages_swapin_swapout_decompressed_compressor={:?} task_runnable_raw_instructions_pageins_read_bytes_footprint={:?}",
                        b.at,
                        now.saturating_sub(b.at),
                        b.usage,
                        b.ticks,
                        b.pages,
                        b.progress,
                    );
                }
                eprintln!(
                    "stall-watch: at={now} heartbeat={hb} age_ms={age} poll_gap_ms={gap} teardown={exiting} process_cpu_s={:?} faults={:?} host_busy_total={:?} host_pages_swapin_swapout_decompressed_compressor={:?} task_runnable_raw_instructions_pageins_read_bytes_footprint={:?}",
                    super::clock::process_cpu_secs(),
                    super::clock::process_faults(),
                    super::clock::system_cpu_ticks(),
                    host_vm_pages(),
                    task_progress(),
                );
                if !exiting && age >= STALL_MS {
                    let usage = super::clock::thread_cpu_table();
                    let at = since_start_ms();
                    if HEARTBEAT_MS.load(Ordering::SeqCst) == hb {
                        if let (Some((start, before)), Some(after)) = (&prior_threads, &usage) {
                            eprintln!(
                                "stall-workers: heartbeat={hb} from={start} to={at} top_user_system_ms={:?}",
                                busiest_threads(before, after)
                            );
                        }
                        prior_threads = usage.map(|threads| (at, threads));
                    }
                }
            } else if !exiting
                && refresh_baseline(now, baselines.back().map_or(0, |b| b.at), age, gap)
            {
                if baselines.len() == 3 {
                    baselines.pop_front();
                }
                baselines.push_back(Baseline {
                    progress: task_progress(),
                    usage: super::clock::process_usage(),
                    ticks: super::clock::system_cpu_ticks(),
                    pages: host_vm_pages(),
                    at: since_start_ms(),
                });
            }
        }
        if exiting && exit_seen_ms == 0 {
            exit_seen_ms = now;
        }
        if exiting && now.saturating_sub(exit_seen_ms) > EXIT_KILL_MS {
            let code = EXIT_CODE.load(Ordering::SeqCst);
            eprintln!(
                "stall-sample: teardown still wedged {} ms after AppExit — _exit({code})",
                now.saturating_sub(exit_seen_ms)
            );
            use std::io::Write;
            let _ = std::io::stdout().flush();
            // SAFETY: terminates the process at once, taking no locks and running no atexit
            // handlers, which the wedge may own.
            unsafe { libc::_exit(code as i32) };
        }
        // Automated load runs still need heartbeat diagnostics and the teardown
        // backstop. Skip only the external sampler, which suspends target threads.
        if heartbeat_only {
            continue;
        }
        let age = now.saturating_sub(hb);
        if !exiting && now < STARTUP_GRACE_MS {
            continue;
        }
        // On a hermetic capture the backstop above still runs; there is nowhere to put a sample.
        let Some(dir) = dir.as_deref() else { continue };
        let threshold = if exiting { EXIT_STALL_MS } else { STALL_MS };
        // Sampling suspends every thread. A long stall must not trigger another
        // suspension each time the rate limit expires without a new heartbeat.
        if age > threshold
            && sampled_beat != Some((hb, exiting))
            && taken < SAMPLE_CAP
            // The gap gates between samples only, or no sample could land in the first
            // `SAMPLE_GAP_MS` of uptime.
            && (taken == 0 || now.saturating_sub(last_sample_ms) > SAMPLE_GAP_MS)
        {
            // Not while an audio device is open: `sample` suspends the audio IO thread and the
            // sound server times the client out, a crackle. Teardown samples regardless.
            if !exiting && crate::sound::output::device_open() && !force {
                if !declined {
                    eprintln!(
                        "stall-sample: main thread stale {age} ms — NOT sampled: an audio \
                         device is open, and `sample` suspending the process is itself a \
                         crackle. `WOW_STALL_SAMPLE=force` to sample anyway."
                    );
                    declined = true;
                }
                continue;
            }
            if HEARTBEAT_MS.load(Ordering::SeqCst) != hb {
                continue;
            }
            sampled_beat = Some((hb, exiting));
            taken += 1;
            last_sample_ms = now;
            let _ = std::fs::create_dir_all(dir);
            let file = dir.join(format!(
                "stall-{}{}.txt",
                std::process::id(),
                if exiting {
                    format!("-teardown-{now}")
                } else {
                    format!("-{now}")
                }
            ));
            // 1 s in-frame so the stall dominates the capture; 2 s at teardown, where the wedge
            // holds throughout.
            // On a thread of its own: a `sample` that never returns must not hold the backstop.
            let pid = pid.clone();
            std::thread::spawn(move || {
                // Concurrent samples suspend several clients and compete for memory.
                // Never wait for the other client or delay the teardown watchdog.
                let _guard = if let Some(path) = std::env::var_os("BENILLA_QA_SAMPLE_LOCK") {
                    let lock = match std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                    {
                        Ok(lock) => lock,
                        Err(err) => {
                            eprintln!("stall-sample: cannot open QA sample lock: {err}");
                            return;
                        }
                    };
                    match lock.try_lock() {
                        Ok(()) => Some(lock),
                        Err(std::fs::TryLockError::WouldBlock) => {
                            eprintln!("stall-sample: skipped concurrent QA sample at {age} ms");
                            return;
                        }
                        Err(err) => {
                            eprintln!("stall-sample: cannot lock QA sampler: {err}");
                            return;
                        }
                    }
                } else {
                    None
                };
                if HEARTBEAT_MS.load(Ordering::SeqCst) != hb {
                    return;
                }
                eprintln!(
                    "stall-sample: main thread stale {age} ms{} — sampling to {}",
                    if exiting { " (teardown)" } else { "" },
                    file.display()
                );
                let start = Instant::now();
                let status = std::process::Command::new("/usr/bin/sample")
                    .arg(&pid)
                    .arg(if exiting { "2" } else { "1" })
                    .arg("-file")
                    .arg(&file)
                    .status();
                eprintln!(
                    "stall-sample: sampler finished after {} ms, status={status:?}",
                    start.elapsed().as_millis()
                );
            });
        }
    }
}

/// `WOW_STALL_INJECT=<at_secs>:<ms>`: one deliberate main-thread sleep, mid-run.
#[derive(Resource)]
struct StallInject {
    at: f32,
    ms: u64,
    fired: bool,
}

fn stall_inject(mut inject: ResMut<StallInject>, time: Res<Time<Real>>) {
    if !inject.fired && time.elapsed_secs() >= inject.at {
        inject.fired = true;
        warn!("stall-inject: sleeping the main thread {} ms", inject.ms);
        std::thread::sleep(Duration::from_millis(inject.ms));
    }
}

/// `WOW_TEARDOWN_INJECT=<ms>`: this resource's `Drop` sleeps on the main thread during `App`
/// teardown, wedging World drop.
#[derive(Resource)]
struct TeardownWedge(u64);

impl Drop for TeardownWedge {
    fn drop(&mut self) {
        eprintln!("teardown-inject: wedging World drop {} ms", self.0);
        std::thread::sleep(Duration::from_millis(self.0));
    }
}
