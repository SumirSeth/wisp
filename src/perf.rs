//! Optional buffered QPC tracing and test hooks. Without perf-trace, there are
//! no clocks, buffers or environment reads, and the hooks compile away.
#[cfg(feature = "perf-trace")]
mod enabled {
    use std::cell::RefCell;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    fn ticks() -> i64 {
        let mut value = 0;
        unsafe {
            let _ = QueryPerformanceCounter(&mut value);
        }
        value
    }
    #[derive(Default)]
    struct Trace {
        rows: Vec<(&'static str, i64, i64)>,
        pending: Option<(&'static str, i64)>,
    }
    thread_local! { static TRACE: RefCell<Trace> = RefCell::new(Trace::default()); }
    static BACKGROUND: std::sync::Mutex<Vec<(&'static str, i64)>> = std::sync::Mutex::new(Vec::new());
    pub struct Session(i64);
    impl Session {
        pub fn new() -> Self {
            TRACE.with(|t| t.borrow_mut().rows.reserve(8192));
            Self(ticks())
        }
    }
    impl Drop for Session {
        fn drop(&mut self) {
            let Some(path) = std::env::var_os("WISP_PERF_TRACE") else {
                return;
            };
            let mut frequency = 0;
            unsafe {
                let _ = QueryPerformanceFrequency(&mut frequency);
            }
            let scale = 1000.0 / frequency as f64;
            let mut output = String::from("metric,start_ms,duration_ms\n");
            TRACE.with(|t| {
                for (name, start, end) in &t.borrow().rows {
                    use std::fmt::Write;
                    let _ = writeln!(
                        output,
                        "{name},{:.6},{:.6}",
                        (start - self.0) as f64 * scale,
                        (end - start) as f64 * scale
                    );
                }
            });
            use std::fmt::Write;
            for (name, start) in BACKGROUND.lock().unwrap().drain(..) {
                let _ = writeln!(output, "{name},{:.6},0", (start - self.0) as f64 * scale);
            }
            let _ = std::fs::write(path, output);
        }
    }
    pub struct Span(&'static str, i64);
    impl Span {
        pub fn new(name: &'static str) -> Self {
            Self(name, ticks())
        }
    }
    impl Drop for Span {
        fn drop(&mut self) {
            TRACE.with(|t| t.borrow_mut().rows.push((self.0, self.1, ticks())));
        }
    }
    pub fn background_event(name: &'static str) {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ENABLED.get_or_init(|| hook_on("WISP_PERF_TRACE")) {
            let now = ticks();
            BACKGROUND.lock().unwrap().push((name, now));
        }
    }
    pub fn event(name: &'static str) {
        let now = ticks();
        TRACE.with(|t| t.borrow_mut().rows.push((name, now, now)));
    }
    pub fn input(name: &'static str) {
        TRACE.with(|t| {
            let mut t = t.borrow_mut();
            if t.pending.is_none() {
                t.pending = Some((name, ticks()));
            }
        });
    }
    /// A test-harness setting from the environment.
    pub fn hook(name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
    pub fn hook_on(name: &str) -> bool {
        std::env::var_os(name).is_some()
    }
    /// How many times slower animations run, for smooth screen recordings.
    pub fn slowdown() -> f32 {
        // Read once: every animation frame asks.
        static SLOWDOWN: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
        *SLOWDOWN.get_or_init(|| {
            hook("WISP_CAPTURE_SLOWDOWN")
                .and_then(|s| s.parse().ok())
                .unwrap_or(1.0f32)
                .max(1.0)
        })
    }
    pub fn present() {
        let now = ticks();
        TRACE.with(|t| {
            let mut t = t.borrow_mut();
            t.rows.push(("content_frame", now, now));
            if let Some((name, start)) = t.pending.take() {
                t.rows.push((name, start, now));
            }
        });
    }
}
#[cfg(feature = "perf-trace")]
pub use enabled::*;
#[cfg(not(feature = "perf-trace"))]
mod disabled {
    pub struct Session;
    impl Session {
        #[inline(always)]
        pub fn new() -> Self {
            Self
        }
    }
    pub struct Span;
    impl Span {
        #[inline(always)]
        pub fn new(_: &'static str) -> Self {
            Self
        }
    }
    #[inline(always)]
    pub fn background_event(_: &'static str) {}
    #[inline(always)]
    pub fn event(_: &'static str) {}
    #[inline(always)]
    pub fn input(_: &'static str) {}
    #[inline(always)]
    pub fn present() {}
    #[inline(always)]
    pub fn hook(_: &str) -> Option<String> {
        None
    }
    #[inline(always)]
    pub fn hook_on(_: &str) -> bool {
        false
    }
    #[inline(always)]
    pub fn slowdown() -> f32 {
        1.0
    }
}
#[cfg(not(feature = "perf-trace"))]
pub use disabled::*;
