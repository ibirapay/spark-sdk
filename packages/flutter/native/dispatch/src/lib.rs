// Generated native runtime shared by the callback relay and opt-in dispatch.
// Borrowed pointers stay valid while their FFI caller blocks. Owned payloads
// pass through the request without cloning their native allocations.
#![allow(non_snake_case, non_upper_case_globals, dead_code)]
// Generated adapters use the same transfer path for void and value results.
#![allow(clippy::unused_unit, clippy::let_unit_value, clippy::unit_arg, clippy::let_and_return)]
use std::{
    any::Any,
    collections::{HashMap, VecDeque},
    ffi::{c_char, c_void, CStr},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Condvar, Mutex, OnceLock,
    },
    time::Duration,
};
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RustBuffer {
    capacity: u64,
    len: u64,
    data: *mut u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RustCallStatus {
    code: i8,
    error_buf: RustBuffer,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ForeignBytes {
    len: i32,
    data: *const u8,
}
const CALL_UNEXPECTED_ERROR: i8 = 2;
// Only generated C ABI argument/result tuples enter this wrapper. Pointer
// pointees are kept alive by the synchronously blocked FFI caller. The owner
// does not access them concurrently with the worker.
struct Transfer<T>(T);
unsafe impl<T> Send for Transfer<T> {}
impl<T> Transfer<T> {
    fn take(self) -> T {
        self.0
    }
}
/// Queued work for the owning isolate. `run` executes on that isolate's
/// thread. If the isolate has gone, `abandon` runs instead, on whichever thread
/// found out, and `run` is dropped without running.
struct Job {
    run: Box<dyn FnOnce() + Send>,
    abandon: Box<dyn FnOnce() + Send>,
}
impl Job {
    fn new(run: impl FnOnce() + Send + 'static) -> Self {
        Self::with_abandon(run, || {})
    }
    fn with_abandon(
        run: impl FnOnce() + Send + 'static,
        abandon: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self { run: Box::new(run), abandon: Box::new(abandon) }
    }
}
fn abandon_all(jobs: impl IntoIterator<Item = Job>) {
    for job in jobs {
        drop(job.run);
        (job.abandon)();
    }
}
type CurrentIsolate = unsafe extern "C" fn() -> *mut c_void;
type PostCObject = unsafe extern "C" fn(i64, *mut DartCObject) -> bool;
type MainPortId = unsafe extern "C" fn() -> i64;
/// `Dart_GetMainPortId`, when the VM provides it. There is one Dart VM per
/// process.
static MAIN_PORT_ID: OnceLock<MainPortId> = OnceLock::new();
#[repr(C)]
struct DartApiEntry {
    name: *const c_char,
    function: *const (),
}
#[repr(C)]
struct DartApi {
    major: i32,
    minor: i32,
    functions: *const DartApiEntry,
}
/// A `Dart_CObject` holding `null` (`Dart_CObject_kNull`) or an integer
/// (`Dart_CObject_kInt64`). The value array is at least as large as the C
/// union, so the VM never reads past it.
#[repr(C)]
struct DartCObject {
    kind: i32,
    value: [u64; 5],
}
impl DartCObject {
    fn null() -> Self {
        Self { kind: 0, value: [0; 5] }
    }
    fn int64(value: i64) -> Self {
        Self { kind: 3, value: [value as u64, 0, 0, 0, 0] }
    }
}
unsafe fn dart_api_function(data: *const DartApi, name: &[u8]) -> Option<*const ()> {
    if data.is_null() || (*data).major != 2 {
        return None;
    }
    let mut entry = (*data).functions;
    while !(*entry).name.is_null() {
        if CStr::from_ptr((*entry).name).to_bytes() == name {
            return Some((*entry).function);
        }
        entry = entry.add(1);
    }
    None
}
#[cfg(target_os = "android")]
fn log_warning(message: &str) {
    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(priority: i32, tag: *const c_char, text: *const c_char) -> i32;
    }
    const ANDROID_LOG_WARN: i32 = 5;
    if let Ok(text) = std::ffi::CString::new(message) {
        unsafe {
            __android_log_write(ANDROID_LOG_WARN, c"uniffi-dart".as_ptr(), text.as_ptr());
        }
    }
}
#[cfg(not(target_os = "android"))]
fn log_warning(message: &str) {
    eprintln!("uniffi-dart: {message}");
}
fn warn_once(flag: &AtomicBool, message: &str) {
    if !flag.swap(true, Ordering::Relaxed) {
        log_warning(message);
    }
}
static STALL_WARNED: AtomicBool = AtomicBool::new(false);
static DROP_WARNED: AtomicBool = AtomicBool::new(false);
static FAILED_WARNED: AtomicBool = AtomicBool::new(false);
const STALL_WARNING_AFTER: Duration = Duration::from_secs(2);
fn warn_stalled() {
    warn_once(
        &STALL_WARNED,
        "a synchronous callback has waited 2 s for its Dart isolate to run it, and is still \
         waiting. If that isolate is blocked in a synchronous Rust call that waits for this \
         thread, the program is deadlocked: make that Rust call async, or generate the \
         bindings with callback_dispatch = true.",
    );
}
fn warn_dropped() {
    warn_once(
        &DROP_WARNED,
        "dropped a callback because the Dart isolate that registered it has exited, for \
         example after a hot restart. Calls that return nothing and can't throw are dropped \
         as if they had succeeded. Other calls fail with an unexpected error.",
    );
}
fn warn_failed() {
    warn_once(
        &FAILED_WARNED,
        "a callback that returns nothing threw on its Dart isolate after the Rust call had \
         returned, so Rust could not see the error.",
    );
}
/// Reports an unexpected error to a caller whose Dart isolate has gone.
unsafe fn relay_failed(status: *mut RustCallStatus) {
    if !status.is_null() {
        (*status).code = CALL_UNEXPECTED_ERROR;
        (*status).error_buf = RustBuffer { capacity: 0, len: 0, data: std::ptr::null_mut() };
    }
}
#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    active: usize,
    notified: bool,
    closed: bool,
    dead: bool,
}
struct Endpoint {
    id: u64,
    port: i64,
    post: PostCObject,
    current_isolate: Option<CurrentIsolate>,
    owner_isolate: usize,
    owner_main_port: i64,
    state: Mutex<State>,
    ready: Condvar,
    vtables: Mutex<HashMap<&'static str, Box<dyn Any + Send + Sync>>>,
}
impl Endpoint {
    /// Posts `message` to the owner's port. A failed post means the isolate
    /// has exited: the endpoint dies and returns its queued jobs for
    /// abandoning outside the lock.
    fn post(&self, state: &mut State, mut message: DartCObject) -> Result<(), Vec<Job>> {
        if state.dead {
            return Err(Vec::new());
        }
        if unsafe { (self.post)(self.port, &mut message) } {
            Ok(())
        } else {
            state.dead = true;
            Err(state.jobs.drain(..).collect())
        }
    }
    /// Posts `null` to the owner's port, which runs `uniffi_dispatch_drain`
    /// there, and returns the jobs to abandon if the owner has exited.
    fn wake(&self, state: &mut State) -> Vec<Job> {
        match self.post(state, DartCObject::null()) {
            Ok(()) => {
                state.notified = true;
                Vec::new()
            }
            Err(abandoned) => abandoned,
        }
    }
    /// Posts a Rust future's wake-up to the owner as an integer. It is dropped
    /// if the owner has exited.
    fn resume(&self, message: i64) {
        let abandoned = {
            let mut s = self.state.lock().unwrap();
            self.post(&mut s, DartCObject::int64(message)).err().unwrap_or_default()
        };
        abandon_all(abandoned);
    }
    /// Queues a job and wakes the owner for it. While the owner is draining or
    /// pumping it will see the job anyway, and it is alive. Otherwise every
    /// push posts, so a dead isolate is noticed on the next call even if an
    /// earlier wake-up was lost with it. Extra wake-ups find an empty queue.
    fn push(&self, job: Job) {
        let abandoned = {
            let mut s = self.state.lock().unwrap();
            if s.dead {
                vec![job]
            } else {
                assert!(!s.closed, "dispatch after close");
                s.jobs.push_back(job);
                self.ready.notify_one();
                if s.active == 0 {
                    self.wake(&mut s)
                } else {
                    Vec::new()
                }
            }
        };
        abandon_all(abandoned);
    }
    /// Checks that the owner is still alive, abandoning queued jobs if not.
    fn probe(&self) {
        let abandoned = {
            let mut s = self.state.lock().unwrap();
            self.wake(&mut s)
        };
        abandon_all(abandoned);
    }
    fn is_dead(&self) -> bool {
        self.state.lock().unwrap().dead
    }
    fn enter(&self, drain: bool) {
        OWNERS.with(|owners| owners.borrow_mut().push(self.id));
        let mut s = self.state.lock().unwrap();
        assert!(!s.closed);
        if drain {
            s.notified = false;
        }
        s.active += 1;
    }
    fn leave(&self) {
        OWNERS.with(|owners| assert_eq!(owners.borrow_mut().pop(), Some(self.id)));
        let abandoned = {
            let mut s = self.state.lock().unwrap();
            s.active -= 1;
            if s.active == 0 && !s.jobs.is_empty() {
                self.wake(&mut s)
            } else {
                Vec::new()
            }
        };
        abandon_all(abandoned);
    }
    fn pump(&self, wait: bool) -> bool {
        let job = {
            let mut s = self.state.lock().unwrap();
            while wait && s.jobs.is_empty() {
                let (next, timeout) =
                    self.ready.wait_timeout(s, Duration::from_millis(10)).unwrap();
                s = next;
                if timeout.timed_out() {
                    break;
                }
            }
            s.jobs.pop_front()
        };
        if let Some(job) = job {
            (job.run)();
            true
        } else {
            false
        }
    }
    /// True on the owning isolate's thread: while it drains or pumps this
    /// endpoint, or whenever the VM reports that isolate as current. A new
    /// isolate can reuse an exited one's address, for example after a hot
    /// restart, but not its main port, so that is compared too when the VM
    /// provides it.
    fn on_owner_thread(&self) -> bool {
        OWNERS.with(|owners| owners.borrow().last() == Some(&self.id))
            || self.current_isolate.is_some_and(|current| unsafe {
                current() as usize == self.owner_isolate
                    && MAIN_PORT_ID.get().is_none_or(|main_port| main_port() == self.owner_main_port)
            })
    }
    fn vtable<T: Clone + 'static>(&self, name: &'static str) -> T {
        self.vtables.lock().unwrap().get(name).unwrap().downcast_ref::<T>().unwrap().clone()
    }
}
thread_local! { static OWNERS: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) }; }
static NEXT: AtomicU64 = AtomicU64::new(1);
fn next_id() -> u64 {
    let mut current = NEXT.load(Ordering::Relaxed);
    loop {
        let next = current.checked_add(2).expect("dispatch handle space exhausted");
        match NEXT.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return current,
            Err(actual) => current = actual,
        }
    }
}
static ENDPOINTS: OnceLock<Mutex<HashMap<u64, Arc<Endpoint>>>> = OnceLock::new();
fn endpoints() -> &'static Mutex<HashMap<u64, Arc<Endpoint>>> {
    ENDPOINTS.get_or_init(Default::default)
}
fn endpoint(id: u64) -> Arc<Endpoint> {
    endpoints().lock().unwrap().get(&id).expect("unknown dispatch endpoint").clone()
}
/// Runs `f` on the endpoint's isolate and returns its result: inline when this
/// is already that isolate's thread, otherwise by queueing it and blocking.
/// Returns `None` if the isolate has gone.
fn dispatch<R: Send + 'static>(
    ep: &Arc<Endpoint>,
    f: impl FnOnce() -> R + Send + 'static,
) -> Option<R> {
    if ep.on_owner_thread() {
        return Some(f());
    }
    let (tx, rx) = mpsc::sync_channel(1);
    // Abandoning drops `run` and with it `tx`, which ends the wait below.
    ep.push(Job::new(move || {
        let _ = tx.send(f());
    }));
    match rx.recv_timeout(STALL_WARNING_AFTER) {
        Ok(value) => Some(value),
        Err(mpsc::RecvTimeoutError::Disconnected) => None,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            ep.probe();
            if !ep.is_dead() {
                warn_stalled();
            }
            rx.recv().ok()
        }
    }
}
/// Runs `f` on the endpoint's isolate without waiting for it: inline on that
/// isolate's thread, otherwise queued. If the isolate has gone, `abandon` runs.
fn post_to_owner(
    ep: &Arc<Endpoint>,
    f: impl FnOnce() + Send + 'static,
    abandon: impl FnOnce() + Send + 'static,
) {
    if ep.on_owner_thread() {
        f();
    } else {
        ep.push(Job::with_abandon(f, abandon));
    }
}
struct Active(Arc<Endpoint>);
impl Drop for Active {
    fn drop(&mut self) {
        self.0.leave();
    }
}
#[no_mangle]
/// # Safety
/// `data` must be `NativeApi.initializeApiDLData` from the current Dart VM, and
/// `port` the native port of a `RawReceivePort` owned by the calling isolate.
unsafe extern "C" fn uniffi_dispatch_create(port: i64, data: *const DartApi) -> u64 {
    let (Some(current), Some(post)) = (
        dart_api_function(data, b"Dart_CurrentIsolate"),
        dart_api_function(data, b"Dart_PostCObject"),
    ) else {
        return 0;
    };
    let current = std::mem::transmute::<*const (), CurrentIsolate>(current);
    let post = std::mem::transmute::<*const (), PostCObject>(post);
    let owner_isolate = current() as usize;
    if owner_isolate == 0 {
        return 0;
    }
    let owner_main_port = match dart_api_function(data, b"Dart_GetMainPortId") {
        Some(main_port) => {
            let main_port = std::mem::transmute::<*const (), MainPortId>(main_port);
            let _ = MAIN_PORT_ID.set(main_port);
            main_port()
        }
        None => 0,
    };
    create_endpoint(port, post, Some(current), owner_isolate, owner_main_port)
}
fn create_endpoint(
    port: i64,
    post: PostCObject,
    current_isolate: Option<CurrentIsolate>,
    owner_isolate: usize,
    owner_main_port: i64,
) -> u64 {
    let id = next_id();
    endpoints().lock().unwrap().insert(
        id,
        Arc::new(Endpoint {
            id,
            port,
            post,
            current_isolate,
            owner_isolate,
            owner_main_port,
            state: Mutex::new(State::default()),
            ready: Condvar::new(),
            vtables: Mutex::new(HashMap::new()),
        }),
    );
    id
}
/// Runs queued jobs on the owning isolate's thread, called from its port.
#[no_mangle]
pub extern "C" fn uniffi_dispatch_drain(id: u64) {
    let Some(ep) = endpoints().lock().unwrap().get(&id).cloned() else {
        return;
    };
    ep.enter(true);
    let _active = Active(ep.clone());
    for _ in 0..64 {
        if !ep.pump(false) {
            break;
        }
    }
}
/// Whether calls are queued for the endpoint's isolate to run.
#[no_mangle]
pub extern "C" fn uniffi_dispatch_pending(id: u64) -> bool {
    let Some(ep) = endpoints().lock().unwrap().get(&id).cloned() else {
        return false;
    };
    let pending = !ep.state.lock().unwrap().jobs.is_empty();
    pending
}
/// The continuation the bindings give a Rust future when they poll it, in
/// place of a `NativeCallable.listener`. Rust may call it from any thread,
/// including after the polling isolate has exited, for example in a hot
/// restart, when calling a listener would crash. `data` holds the isolate's
/// endpoint in its upper 32 bits and the isolate's id for the future in its
/// lower 32. The wake-up is posted to the isolate's port as `id << 8 |
/// poll_result`, and dropped if the isolate has exited.
#[no_mangle]
pub extern "C" fn uniffi_dispatch_continue(data: u64, poll_result: i8) {
    let Some(ep) = endpoints().lock().unwrap().get(&(data >> 32)).cloned() else {
        return;
    };
    ep.resume((((data & 0xffff_ffff) << 8) | u64::from(poll_result as u8)) as i64);
}
/// The endpoint of the isolate that owns each callback handle the relay has
/// given out. Handles come from one counter for the whole process, so each one
/// names one object in one isolate, and none is reused.
static HANDLES: OnceLock<Mutex<HashMap<u64, u64>>> = OnceLock::new();
static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);
fn handles() -> &'static Mutex<HashMap<u64, u64>> {
    HANDLES.get_or_init(Default::default)
}
/// A new callback handle, owned by the endpoint's isolate. Handles are odd,
/// as UniFFI requires of foreign handles.
#[no_mangle]
pub extern "C" fn uniffi_dispatch_handle_new(ep: u64) -> u64 {
    let handle = NEXT_HANDLE.fetch_add(2, Ordering::Relaxed);
    handles().lock().unwrap().insert(handle, ep);
    handle
}
/// Forgets a callback handle that Rust has given up: freed, or passed back
/// to Dart.
#[no_mangle]
pub extern "C" fn uniffi_dispatch_handle_release(handle: u64) {
    handles().lock().unwrap().remove(&handle);
}
/// The inline vtables that isolates have installed for one callback type, in
/// install order. Each call goes to the isolate that owns its handle, so
/// several isolates can implement the same type at once.
struct Slots<V> {
    installed: Mutex<Vec<(Arc<Endpoint>, V)>>,
}
impl<V: Copy> Slots<V> {
    const fn new() -> Self {
        Self { installed: Mutex::new(Vec::new()) }
    }
    fn install(&self, ep: Arc<Endpoint>, inline: V) {
        let mut installed = self.installed.lock().unwrap();
        installed.retain(|(other, _)| other.id != ep.id);
        installed.push((ep, inline));
    }
    /// The endpoint and inline vtable for a call on `handle`. An exited
    /// isolate keeps its entry, so its handles fail or are dropped there. A
    /// handle the relay didn't give out goes to the isolate that installed
    /// last, which fails it as stale, as UniFFI's single vtable would.
    fn route(&self, handle: u64) -> (Arc<Endpoint>, V) {
        let owner = handles().lock().unwrap().get(&handle).copied();
        let installed = self.installed.lock().unwrap();
        let (ep, inline) = owner
            .and_then(|id| installed.iter().rev().find(|(ep, _)| ep.id == id))
            .or(installed.last())
            .expect("relay vtable installed before use");
        (ep.clone(), *inline)
    }
}
/// An object that a NativeFinalizer handed over, and its type's free.
struct Reap {
    token: usize,
    free: unsafe fn(usize),
}
static REAPER: OnceLock<mpsc::Sender<Reap>> = OnceLock::new();
/// The thread that frees Rust objects for the bindings' NativeFinalizers,
/// started when the first object type registers its free. A finalizer
/// callback runs during garbage collection or isolate group shutdown, on any
/// thread, and must not call into the Dart VM. An object's Drop can, for
/// example by releasing a Dart callback, which posts to its isolate. So the
/// callback only queues the object, and this thread frees it, as Kotlin's
/// Cleaner thread does.
fn reaper() -> &'static mpsc::Sender<Reap> {
    REAPER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Reap>();
        std::thread::Builder::new()
            .name("uniffi-dart-free".into())
            .spawn(move || {
                for reap in rx {
                    unsafe { (reap.free)(reap.token) };
                }
            })
            .expect("uniffi-dart free thread");
        tx
    })
}
fn reap(token: usize, free: unsafe fn(usize)) {
    let _ = reaper().send(Reap { token, free });
}
/// Checks every endpoint for an exited isolate, so jobs queued to it complete
/// with an error instead of waiting forever. Called when a vtable is installed,
/// which a new isolate does after a hot restart.
fn probe_endpoints() {
    let all: Vec<_> = endpoints().lock().unwrap().values().cloned().collect();
    for ep in all {
        ep.probe();
    }
}
#[no_mangle]
pub extern "C" fn breez_sdk_spark_bindings_dart_dispatch_relay_abi_hash() -> u64 { 0x995f1013d029b6ed }
pub mod relay_breez_sdk_spark {
use super::*;
pub type CallbackInterfaceBitcoinChainServiceMethod0 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceBitcoinChainServiceMethod1 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceBitcoinChainServiceMethod2 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceBitcoinChainServiceMethod3 = unsafe extern "C" fn(u64, ForeignFutureCompleteU32, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceBitcoinChainServiceMethod4 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceBitcoinChainServiceMethod5 = unsafe extern "C" fn(u64, RustBuffer, u32, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceBitcoinChainServiceMethod6 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceBitcoinChainServiceMethod7 = unsafe extern "C" fn(u64, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceCpfpSignerMethod0 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceEventListenerMethod0 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalBreezSignerMethod0 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalBreezSignerMethod1 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalBreezSignerMethod2 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalBreezSignerMethod3 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalBreezSignerMethod4 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalBreezSignerMethod5 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalBreezSignerMethod6 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSigningSignerMethod0 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSigningSignerMethod1 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSigningSignerMethod2 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSigningSignerMethod3 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod0 = unsafe extern "C" fn(u64, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod1 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod10 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod11 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod12 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod13 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod14 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod15 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod16 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod17 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod18 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod19 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod2 = unsafe extern "C" fn(u64, *mut i8, *mut RustCallStatus) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod3 = unsafe extern "C" fn(u64, *mut i8, *mut RustCallStatus) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod4 = unsafe extern "C" fn(u64, u32, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod5 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod6 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod7 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod8 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceExternalSparkSignerMethod9 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceFiatServiceMethod0 = unsafe extern "C" fn(u64, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceFiatServiceMethod1 = unsafe extern "C" fn(u64, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceFree = unsafe extern "C" fn(u64) -> ();
pub type CallbackInterfaceLoggerMethod0 = unsafe extern "C" fn(u64, RustBuffer, *mut std::ffi::c_void, *mut RustCallStatus) -> ();
pub type CallbackInterfacePaymentObserverMethod0 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfacePaymentObserverMethod1 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfacePrfProviderMethod0 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfacePrfProviderMethod1 = unsafe extern "C" fn(u64, ForeignFutureCompleteI8, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfacePrfProviderMethod2 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfacePrfProviderMethod3 = unsafe extern "C" fn(u64, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceRestClientMethod0 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceRestClientMethod1 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceRestClientMethod2 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceSessionStoreMethod0 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceSessionStoreMethod1 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageBackendMethod0 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompletePointer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod0 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod1 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod10 = unsafe extern "C" fn(u64, RustBuffer, u32, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod11 = unsafe extern "C" fn(u64, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod12 = unsafe extern "C" fn(u64, RustBuffer, u32, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod13 = unsafe extern "C" fn(u64, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod14 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod15 = unsafe extern "C" fn(u64, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod16 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod17 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod18 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod19 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod2 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod20 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod21 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod22 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod23 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod24 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod25 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteU64, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod26 = unsafe extern "C" fn(u64, RustBuffer, u64, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod27 = unsafe extern "C" fn(u64, u32, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod28 = unsafe extern "C" fn(u64, ForeignFutureCompleteU64, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod29 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod3 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod30 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod31 = unsafe extern "C" fn(u64, u32, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod32 = unsafe extern "C" fn(u64, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod33 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod4 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteI8, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod5 = unsafe extern "C" fn(u64, RustBuffer, RustBuffer, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod6 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod7 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod8 = unsafe extern "C" fn(u64, RustBuffer, ForeignFutureCompleteRustBuffer, u64, *mut ForeignFuture) -> ();
pub type CallbackInterfaceStorageMethod9 = unsafe extern "C" fn(u64, RustBuffer, u32, u64, i8, ForeignFutureCompleteVoid, u64, *mut ForeignFuture) -> ();
pub type ForeignFutureCompleteF32 = unsafe extern "C" fn(u64, ForeignFutureStructF32) -> ();
pub type ForeignFutureCompleteF64 = unsafe extern "C" fn(u64, ForeignFutureStructF64) -> ();
pub type ForeignFutureCompleteI16 = unsafe extern "C" fn(u64, ForeignFutureStructI16) -> ();
pub type ForeignFutureCompleteI32 = unsafe extern "C" fn(u64, ForeignFutureStructI32) -> ();
pub type ForeignFutureCompleteI64 = unsafe extern "C" fn(u64, ForeignFutureStructI64) -> ();
pub type ForeignFutureCompleteI8 = unsafe extern "C" fn(u64, ForeignFutureStructI8) -> ();
pub type ForeignFutureCompletePointer = unsafe extern "C" fn(u64, ForeignFutureStructPointer) -> ();
pub type ForeignFutureCompleteRustBuffer = unsafe extern "C" fn(u64, ForeignFutureStructRustBuffer) -> ();
pub type ForeignFutureCompleteU16 = unsafe extern "C" fn(u64, ForeignFutureStructU16) -> ();
pub type ForeignFutureCompleteU32 = unsafe extern "C" fn(u64, ForeignFutureStructU32) -> ();
pub type ForeignFutureCompleteU64 = unsafe extern "C" fn(u64, ForeignFutureStructU64) -> ();
pub type ForeignFutureCompleteU8 = unsafe extern "C" fn(u64, ForeignFutureStructU8) -> ();
pub type ForeignFutureCompleteVoid = unsafe extern "C" fn(u64, ForeignFutureStructVoid) -> ();
pub type ForeignFutureFree = unsafe extern "C" fn(u64) -> ();
pub type RustFutureContinuationCallback = unsafe extern "C" fn(u64, i8) -> ();
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFuture {
pub r#handle: u64,
pub r#free: ForeignFutureFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructF32 {
pub r#return_value: f32,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructF64 {
pub r#return_value: f64,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructI16 {
pub r#return_value: i16,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructI32 {
pub r#return_value: i32,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructI64 {
pub r#return_value: i64,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructI8 {
pub r#return_value: i8,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructPointer {
pub r#return_value: *const std::ffi::c_void,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructRustBuffer {
pub r#return_value: RustBuffer,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructU16 {
pub r#return_value: u16,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructU32 {
pub r#return_value: u32,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructU64 {
pub r#return_value: u64,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructU8 {
pub r#return_value: u8,
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct ForeignFutureStructVoid {
pub r#call_status: RustCallStatus,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceBitcoinChainService {
pub r#get_address_utxos: CallbackInterfaceBitcoinChainServiceMethod0,
pub r#get_address_txos: CallbackInterfaceBitcoinChainServiceMethod1,
pub r#get_transaction_status: CallbackInterfaceBitcoinChainServiceMethod2,
pub r#tip_height: CallbackInterfaceBitcoinChainServiceMethod3,
pub r#get_transaction_hex: CallbackInterfaceBitcoinChainServiceMethod4,
pub r#get_outspend: CallbackInterfaceBitcoinChainServiceMethod5,
pub r#broadcast_transaction: CallbackInterfaceBitcoinChainServiceMethod6,
pub r#recommended_fees: CallbackInterfaceBitcoinChainServiceMethod7,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceCpfpSigner {
pub r#sign_psbt: CallbackInterfaceCpfpSignerMethod0,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceEventListener {
pub r#on_event: CallbackInterfaceEventListenerMethod0,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceExternalBreezSigner {
pub r#derive_public_key: CallbackInterfaceExternalBreezSignerMethod0,
pub r#sign_ecdsa: CallbackInterfaceExternalBreezSignerMethod1,
pub r#sign_ecdsa_recoverable: CallbackInterfaceExternalBreezSignerMethod2,
pub r#encrypt_ecies: CallbackInterfaceExternalBreezSignerMethod3,
pub r#decrypt_ecies: CallbackInterfaceExternalBreezSignerMethod4,
pub r#sign_hash_schnorr: CallbackInterfaceExternalBreezSignerMethod5,
pub r#hmac_sha256: CallbackInterfaceExternalBreezSignerMethod6,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceExternalSigningSigner {
pub r#derive_public_key: CallbackInterfaceExternalSigningSignerMethod0,
pub r#sign_ecdsa: CallbackInterfaceExternalSigningSignerMethod1,
pub r#sign_ecdsa_recoverable: CallbackInterfaceExternalSigningSignerMethod2,
pub r#sign_hash_schnorr: CallbackInterfaceExternalSigningSignerMethod3,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceExternalSparkSigner {
pub r#get_identity_public_key: CallbackInterfaceExternalSparkSignerMethod0,
pub r#get_public_key_for_leaf: CallbackInterfaceExternalSparkSignerMethod1,
pub r#is_remote: CallbackInterfaceExternalSparkSignerMethod2,
pub r#supports_adaptor_v2: CallbackInterfaceExternalSparkSignerMethod3,
pub r#get_static_deposit_public_key: CallbackInterfaceExternalSparkSignerMethod4,
pub r#sign_authentication_challenge: CallbackInterfaceExternalSparkSignerMethod5,
pub r#sign_message: CallbackInterfaceExternalSparkSignerMethod6,
pub r#sign_leaf_refund_spend: CallbackInterfaceExternalSparkSignerMethod7,
pub r#sign_frost: CallbackInterfaceExternalSparkSignerMethod8,
pub r#prepare_transfer: CallbackInterfaceExternalSparkSignerMethod9,
pub r#prepare_claim: CallbackInterfaceExternalSparkSignerMethod10,
pub r#prepare_lightning_receive: CallbackInterfaceExternalSparkSignerMethod11,
pub r#prepare_static_deposit: CallbackInterfaceExternalSparkSignerMethod12,
pub r#start_static_deposit_refund: CallbackInterfaceExternalSparkSignerMethod13,
pub r#sign_static_deposit_refund: CallbackInterfaceExternalSparkSignerMethod14,
pub r#start_watchtower_exit_recovery: CallbackInterfaceExternalSparkSignerMethod15,
pub r#sign_watchtower_exit_recovery: CallbackInterfaceExternalSparkSignerMethod16,
pub r#sign_spark_invoice: CallbackInterfaceExternalSparkSignerMethod17,
pub r#prepare_token_transaction: CallbackInterfaceExternalSparkSignerMethod18,
pub r#prepare_static_deposit_claim: CallbackInterfaceExternalSparkSignerMethod19,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceFiatService {
pub r#fetch_fiat_currencies: CallbackInterfaceFiatServiceMethod0,
pub r#fetch_fiat_rates: CallbackInterfaceFiatServiceMethod1,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceLogger {
pub r#log: CallbackInterfaceLoggerMethod0,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfacePaymentObserver {
pub r#before_send: CallbackInterfacePaymentObserverMethod0,
pub r#after_send: CallbackInterfacePaymentObserverMethod1,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfacePrfProvider {
pub r#derive_seeds: CallbackInterfacePrfProviderMethod0,
pub r#is_supported: CallbackInterfacePrfProviderMethod1,
pub r#create_passkey: CallbackInterfacePrfProviderMethod2,
pub r#check_domain_association: CallbackInterfacePrfProviderMethod3,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceRestClient {
pub r#get_request: CallbackInterfaceRestClientMethod0,
pub r#post_request: CallbackInterfaceRestClientMethod1,
pub r#delete_request: CallbackInterfaceRestClientMethod2,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceSessionStore {
pub r#get_session: CallbackInterfaceSessionStoreMethod0,
pub r#set_session: CallbackInterfaceSessionStoreMethod1,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceStorage {
pub r#delete_cached_item: CallbackInterfaceStorageMethod0,
pub r#get_cached_item: CallbackInterfaceStorageMethod1,
pub r#set_cached_item: CallbackInterfaceStorageMethod2,
pub r#list_payments: CallbackInterfaceStorageMethod3,
pub r#apply_payment_update: CallbackInterfaceStorageMethod4,
pub r#insert_payment_metadata: CallbackInterfaceStorageMethod5,
pub r#get_payment_by_id: CallbackInterfaceStorageMethod6,
pub r#get_payment_by_invoice: CallbackInterfaceStorageMethod7,
pub r#get_payments_by_parent_ids: CallbackInterfaceStorageMethod8,
pub r#add_deposit: CallbackInterfaceStorageMethod9,
pub r#delete_deposit: CallbackInterfaceStorageMethod10,
pub r#list_deposits: CallbackInterfaceStorageMethod11,
pub r#update_deposit: CallbackInterfaceStorageMethod12,
pub r#list_watched_deposit_addresses: CallbackInterfaceStorageMethod13,
pub r#update_watched_deposit_address: CallbackInterfaceStorageMethod14,
pub r#list_leaf_recoveries: CallbackInterfaceStorageMethod15,
pub r#update_leaf_recovery: CallbackInterfaceStorageMethod16,
pub r#set_lnurl_metadata: CallbackInterfaceStorageMethod17,
pub r#list_contacts: CallbackInterfaceStorageMethod18,
pub r#get_contact: CallbackInterfaceStorageMethod19,
pub r#insert_contact: CallbackInterfaceStorageMethod20,
pub r#delete_contact: CallbackInterfaceStorageMethod21,
pub r#set_cross_chain_swap: CallbackInterfaceStorageMethod22,
pub r#get_cross_chain_swap: CallbackInterfaceStorageMethod23,
pub r#list_active_cross_chain_swaps: CallbackInterfaceStorageMethod24,
pub r#add_outgoing_change: CallbackInterfaceStorageMethod25,
pub r#complete_outgoing_sync: CallbackInterfaceStorageMethod26,
pub r#get_pending_outgoing_changes: CallbackInterfaceStorageMethod27,
pub r#get_last_revision: CallbackInterfaceStorageMethod28,
pub r#insert_incoming_records: CallbackInterfaceStorageMethod29,
pub r#delete_incoming_record: CallbackInterfaceStorageMethod30,
pub r#get_incoming_records: CallbackInterfaceStorageMethod31,
pub r#get_latest_outgoing_change: CallbackInterfaceStorageMethod32,
pub r#update_record_from_incoming: CallbackInterfaceStorageMethod33,
pub r#uniffi_free: CallbackInterfaceFree,
}
#[repr(C)] #[derive(Clone, Copy)] pub struct VTableCallbackInterfaceStorageBackend {
pub r#create_stores: CallbackInterfaceStorageBackendMethod0,
pub r#uniffi_free: CallbackInterfaceFree,
}
static SLOTS_EventListener: Slots<VTableCallbackInterfaceEventListener> = Slots::new();
unsafe extern "C" fn proxy_EventListener_on_event(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_EventListener.route(a0);
    let f = inline.r#on_event;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_EventListener_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_EventListener.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_EventListener: VTableCallbackInterfaceEventListener = VTableCallbackInterfaceEventListener {
r#on_event: proxy_EventListener_on_event,
r#uniffi_free: proxy_EventListener_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_EventListener(ep: u64, inline: *const VTableCallbackInterfaceEventListener) -> *const VTableCallbackInterfaceEventListener {
    probe_endpoints();
    SLOTS_EventListener.install(endpoint(ep), *inline);
    &PROXY_EventListener
}
static SLOTS_Logger: Slots<VTableCallbackInterfaceLogger> = Slots::new();
unsafe extern "C" fn proxy_Logger_log(a0: u64, a1: RustBuffer, a2: *mut std::ffi::c_void, a3: *mut RustCallStatus) -> () {
    let (ep, inline) = SLOTS_Logger.route(a0);
    let f = inline.r#log;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let input = Transfer((a0,a1,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,) = input.take();
            let mut scratch = [0u64; 4];
            let mut status: RustCallStatus = unsafe { std::mem::zeroed() };
            unsafe { f(a0, a1, scratch.as_mut_ptr().cast(), &mut status) };
            if status.code != 0 {
                warn_failed();
            }
        },
        warn_dropped,
    ));
}
unsafe extern "C" fn proxy_Logger_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_Logger.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_Logger: VTableCallbackInterfaceLogger = VTableCallbackInterfaceLogger {
r#log: proxy_Logger_log,
r#uniffi_free: proxy_Logger_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_Logger(ep: u64, inline: *const VTableCallbackInterfaceLogger) -> *const VTableCallbackInterfaceLogger {
    probe_endpoints();
    SLOTS_Logger.install(endpoint(ep), *inline);
    &PROXY_Logger
}
static SLOTS_BitcoinChainService: Slots<VTableCallbackInterfaceBitcoinChainService> = Slots::new();
unsafe extern "C" fn proxy_BitcoinChainService_get_address_utxos(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_BitcoinChainService.route(a0);
    let f = inline.r#get_address_utxos;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_BitcoinChainService_get_address_txos(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_BitcoinChainService.route(a0);
    let f = inline.r#get_address_txos;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_BitcoinChainService_get_transaction_status(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_BitcoinChainService.route(a0);
    let f = inline.r#get_transaction_status;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_BitcoinChainService_tip_height(a0: u64, a1: ForeignFutureCompleteU32, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_BitcoinChainService.route(a0);
    let f = inline.r#tip_height;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructU32 = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_BitcoinChainService_get_transaction_hex(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_BitcoinChainService.route(a0);
    let f = inline.r#get_transaction_hex;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_BitcoinChainService_get_outspend(a0: u64, a1: RustBuffer, a2: u32, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_BitcoinChainService.route(a0);
    let f = inline.r#get_outspend;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_BitcoinChainService_broadcast_transaction(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_BitcoinChainService.route(a0);
    let f = inline.r#broadcast_transaction;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_BitcoinChainService_recommended_fees(a0: u64, a1: ForeignFutureCompleteRustBuffer, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_BitcoinChainService.route(a0);
    let f = inline.r#recommended_fees;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_BitcoinChainService_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_BitcoinChainService.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_BitcoinChainService: VTableCallbackInterfaceBitcoinChainService = VTableCallbackInterfaceBitcoinChainService {
r#get_address_utxos: proxy_BitcoinChainService_get_address_utxos,
r#get_address_txos: proxy_BitcoinChainService_get_address_txos,
r#get_transaction_status: proxy_BitcoinChainService_get_transaction_status,
r#tip_height: proxy_BitcoinChainService_tip_height,
r#get_transaction_hex: proxy_BitcoinChainService_get_transaction_hex,
r#get_outspend: proxy_BitcoinChainService_get_outspend,
r#broadcast_transaction: proxy_BitcoinChainService_broadcast_transaction,
r#recommended_fees: proxy_BitcoinChainService_recommended_fees,
r#uniffi_free: proxy_BitcoinChainService_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_BitcoinChainService(ep: u64, inline: *const VTableCallbackInterfaceBitcoinChainService) -> *const VTableCallbackInterfaceBitcoinChainService {
    probe_endpoints();
    SLOTS_BitcoinChainService.install(endpoint(ep), *inline);
    &PROXY_BitcoinChainService
}
static SLOTS_CpfpSigner: Slots<VTableCallbackInterfaceCpfpSigner> = Slots::new();
unsafe extern "C" fn proxy_CpfpSigner_sign_psbt(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_CpfpSigner.route(a0);
    let f = inline.r#sign_psbt;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_CpfpSigner_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_CpfpSigner.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_CpfpSigner: VTableCallbackInterfaceCpfpSigner = VTableCallbackInterfaceCpfpSigner {
r#sign_psbt: proxy_CpfpSigner_sign_psbt,
r#uniffi_free: proxy_CpfpSigner_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_CpfpSigner(ep: u64, inline: *const VTableCallbackInterfaceCpfpSigner) -> *const VTableCallbackInterfaceCpfpSigner {
    probe_endpoints();
    SLOTS_CpfpSigner.install(endpoint(ep), *inline);
    &PROXY_CpfpSigner
}
static SLOTS_ExternalBreezSigner: Slots<VTableCallbackInterfaceExternalBreezSigner> = Slots::new();
unsafe extern "C" fn proxy_ExternalBreezSigner_derive_public_key(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalBreezSigner.route(a0);
    let f = inline.r#derive_public_key;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalBreezSigner_sign_ecdsa(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalBreezSigner.route(a0);
    let f = inline.r#sign_ecdsa;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalBreezSigner_sign_ecdsa_recoverable(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalBreezSigner.route(a0);
    let f = inline.r#sign_ecdsa_recoverable;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalBreezSigner_encrypt_ecies(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalBreezSigner.route(a0);
    let f = inline.r#encrypt_ecies;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalBreezSigner_decrypt_ecies(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalBreezSigner.route(a0);
    let f = inline.r#decrypt_ecies;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalBreezSigner_sign_hash_schnorr(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalBreezSigner.route(a0);
    let f = inline.r#sign_hash_schnorr;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalBreezSigner_hmac_sha256(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalBreezSigner.route(a0);
    let f = inline.r#hmac_sha256;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalBreezSigner_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_ExternalBreezSigner.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_ExternalBreezSigner: VTableCallbackInterfaceExternalBreezSigner = VTableCallbackInterfaceExternalBreezSigner {
r#derive_public_key: proxy_ExternalBreezSigner_derive_public_key,
r#sign_ecdsa: proxy_ExternalBreezSigner_sign_ecdsa,
r#sign_ecdsa_recoverable: proxy_ExternalBreezSigner_sign_ecdsa_recoverable,
r#encrypt_ecies: proxy_ExternalBreezSigner_encrypt_ecies,
r#decrypt_ecies: proxy_ExternalBreezSigner_decrypt_ecies,
r#sign_hash_schnorr: proxy_ExternalBreezSigner_sign_hash_schnorr,
r#hmac_sha256: proxy_ExternalBreezSigner_hmac_sha256,
r#uniffi_free: proxy_ExternalBreezSigner_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_ExternalBreezSigner(ep: u64, inline: *const VTableCallbackInterfaceExternalBreezSigner) -> *const VTableCallbackInterfaceExternalBreezSigner {
    probe_endpoints();
    SLOTS_ExternalBreezSigner.install(endpoint(ep), *inline);
    &PROXY_ExternalBreezSigner
}
static SLOTS_ExternalSigningSigner: Slots<VTableCallbackInterfaceExternalSigningSigner> = Slots::new();
unsafe extern "C" fn proxy_ExternalSigningSigner_derive_public_key(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSigningSigner.route(a0);
    let f = inline.r#derive_public_key;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSigningSigner_sign_ecdsa(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSigningSigner.route(a0);
    let f = inline.r#sign_ecdsa;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSigningSigner_sign_ecdsa_recoverable(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSigningSigner.route(a0);
    let f = inline.r#sign_ecdsa_recoverable;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSigningSigner_sign_hash_schnorr(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSigningSigner.route(a0);
    let f = inline.r#sign_hash_schnorr;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSigningSigner_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_ExternalSigningSigner.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_ExternalSigningSigner: VTableCallbackInterfaceExternalSigningSigner = VTableCallbackInterfaceExternalSigningSigner {
r#derive_public_key: proxy_ExternalSigningSigner_derive_public_key,
r#sign_ecdsa: proxy_ExternalSigningSigner_sign_ecdsa,
r#sign_ecdsa_recoverable: proxy_ExternalSigningSigner_sign_ecdsa_recoverable,
r#sign_hash_schnorr: proxy_ExternalSigningSigner_sign_hash_schnorr,
r#uniffi_free: proxy_ExternalSigningSigner_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_ExternalSigningSigner(ep: u64, inline: *const VTableCallbackInterfaceExternalSigningSigner) -> *const VTableCallbackInterfaceExternalSigningSigner {
    probe_endpoints();
    SLOTS_ExternalSigningSigner.install(endpoint(ep), *inline);
    &PROXY_ExternalSigningSigner
}
static SLOTS_ExternalSparkSigner: Slots<VTableCallbackInterfaceExternalSparkSigner> = Slots::new();
unsafe extern "C" fn proxy_ExternalSparkSigner_get_identity_public_key(a0: u64, a1: ForeignFutureCompleteRustBuffer, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#get_identity_public_key;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_get_public_key_for_leaf(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#get_public_key_for_leaf;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_is_remote(a0: u64, a1: *mut i8, a2: *mut RustCallStatus) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#is_remote;
    if ep.on_owner_thread() {
        return f(a0, a1, a2);
    }
    let input = Transfer((a0,a1,a2,));
    match dispatch(&ep, move || {
        let (a0,a1,a2,) = input.take();
        Transfer(unsafe { f(a0, a1, a2) })
    }) {
        Some(result) => result.take(),
        None => {
            relay_failed(a2);
            std::mem::zeroed()
        }
    }
}
unsafe extern "C" fn proxy_ExternalSparkSigner_supports_adaptor_v2(a0: u64, a1: *mut i8, a2: *mut RustCallStatus) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#supports_adaptor_v2;
    if ep.on_owner_thread() {
        return f(a0, a1, a2);
    }
    let input = Transfer((a0,a1,a2,));
    match dispatch(&ep, move || {
        let (a0,a1,a2,) = input.take();
        Transfer(unsafe { f(a0, a1, a2) })
    }) {
        Some(result) => result.take(),
        None => {
            relay_failed(a2);
            std::mem::zeroed()
        }
    }
}
unsafe extern "C" fn proxy_ExternalSparkSigner_get_static_deposit_public_key(a0: u64, a1: u32, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#get_static_deposit_public_key;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_sign_authentication_challenge(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#sign_authentication_challenge;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_sign_message(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#sign_message;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_sign_leaf_refund_spend(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#sign_leaf_refund_spend;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_sign_frost(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#sign_frost;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_prepare_transfer(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#prepare_transfer;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_prepare_claim(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#prepare_claim;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_prepare_lightning_receive(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#prepare_lightning_receive;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_prepare_static_deposit(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#prepare_static_deposit;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_start_static_deposit_refund(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#start_static_deposit_refund;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_sign_static_deposit_refund(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#sign_static_deposit_refund;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_start_watchtower_exit_recovery(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#start_watchtower_exit_recovery;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_sign_watchtower_exit_recovery(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#sign_watchtower_exit_recovery;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_sign_spark_invoice(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#sign_spark_invoice;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_prepare_token_transaction(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#prepare_token_transaction;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_prepare_static_deposit_claim(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    let f = inline.r#prepare_static_deposit_claim;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_ExternalSparkSigner_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_ExternalSparkSigner.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_ExternalSparkSigner: VTableCallbackInterfaceExternalSparkSigner = VTableCallbackInterfaceExternalSparkSigner {
r#get_identity_public_key: proxy_ExternalSparkSigner_get_identity_public_key,
r#get_public_key_for_leaf: proxy_ExternalSparkSigner_get_public_key_for_leaf,
r#is_remote: proxy_ExternalSparkSigner_is_remote,
r#supports_adaptor_v2: proxy_ExternalSparkSigner_supports_adaptor_v2,
r#get_static_deposit_public_key: proxy_ExternalSparkSigner_get_static_deposit_public_key,
r#sign_authentication_challenge: proxy_ExternalSparkSigner_sign_authentication_challenge,
r#sign_message: proxy_ExternalSparkSigner_sign_message,
r#sign_leaf_refund_spend: proxy_ExternalSparkSigner_sign_leaf_refund_spend,
r#sign_frost: proxy_ExternalSparkSigner_sign_frost,
r#prepare_transfer: proxy_ExternalSparkSigner_prepare_transfer,
r#prepare_claim: proxy_ExternalSparkSigner_prepare_claim,
r#prepare_lightning_receive: proxy_ExternalSparkSigner_prepare_lightning_receive,
r#prepare_static_deposit: proxy_ExternalSparkSigner_prepare_static_deposit,
r#start_static_deposit_refund: proxy_ExternalSparkSigner_start_static_deposit_refund,
r#sign_static_deposit_refund: proxy_ExternalSparkSigner_sign_static_deposit_refund,
r#start_watchtower_exit_recovery: proxy_ExternalSparkSigner_start_watchtower_exit_recovery,
r#sign_watchtower_exit_recovery: proxy_ExternalSparkSigner_sign_watchtower_exit_recovery,
r#sign_spark_invoice: proxy_ExternalSparkSigner_sign_spark_invoice,
r#prepare_token_transaction: proxy_ExternalSparkSigner_prepare_token_transaction,
r#prepare_static_deposit_claim: proxy_ExternalSparkSigner_prepare_static_deposit_claim,
r#uniffi_free: proxy_ExternalSparkSigner_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_ExternalSparkSigner(ep: u64, inline: *const VTableCallbackInterfaceExternalSparkSigner) -> *const VTableCallbackInterfaceExternalSparkSigner {
    probe_endpoints();
    SLOTS_ExternalSparkSigner.install(endpoint(ep), *inline);
    &PROXY_ExternalSparkSigner
}
static SLOTS_FiatService: Slots<VTableCallbackInterfaceFiatService> = Slots::new();
unsafe extern "C" fn proxy_FiatService_fetch_fiat_currencies(a0: u64, a1: ForeignFutureCompleteRustBuffer, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_FiatService.route(a0);
    let f = inline.r#fetch_fiat_currencies;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_FiatService_fetch_fiat_rates(a0: u64, a1: ForeignFutureCompleteRustBuffer, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_FiatService.route(a0);
    let f = inline.r#fetch_fiat_rates;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_FiatService_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_FiatService.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_FiatService: VTableCallbackInterfaceFiatService = VTableCallbackInterfaceFiatService {
r#fetch_fiat_currencies: proxy_FiatService_fetch_fiat_currencies,
r#fetch_fiat_rates: proxy_FiatService_fetch_fiat_rates,
r#uniffi_free: proxy_FiatService_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_FiatService(ep: u64, inline: *const VTableCallbackInterfaceFiatService) -> *const VTableCallbackInterfaceFiatService {
    probe_endpoints();
    SLOTS_FiatService.install(endpoint(ep), *inline);
    &PROXY_FiatService
}
static SLOTS_PaymentObserver: Slots<VTableCallbackInterfacePaymentObserver> = Slots::new();
unsafe extern "C" fn proxy_PaymentObserver_before_send(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_PaymentObserver.route(a0);
    let f = inline.r#before_send;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_PaymentObserver_after_send(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_PaymentObserver.route(a0);
    let f = inline.r#after_send;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_PaymentObserver_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_PaymentObserver.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_PaymentObserver: VTableCallbackInterfacePaymentObserver = VTableCallbackInterfacePaymentObserver {
r#before_send: proxy_PaymentObserver_before_send,
r#after_send: proxy_PaymentObserver_after_send,
r#uniffi_free: proxy_PaymentObserver_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_PaymentObserver(ep: u64, inline: *const VTableCallbackInterfacePaymentObserver) -> *const VTableCallbackInterfacePaymentObserver {
    probe_endpoints();
    SLOTS_PaymentObserver.install(endpoint(ep), *inline);
    &PROXY_PaymentObserver
}
static SLOTS_PrfProvider: Slots<VTableCallbackInterfacePrfProvider> = Slots::new();
unsafe extern "C" fn proxy_PrfProvider_derive_seeds(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_PrfProvider.route(a0);
    let f = inline.r#derive_seeds;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_PrfProvider_is_supported(a0: u64, a1: ForeignFutureCompleteI8, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_PrfProvider.route(a0);
    let f = inline.r#is_supported;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructI8 = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_PrfProvider_create_passkey(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_PrfProvider.route(a0);
    let f = inline.r#create_passkey;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_PrfProvider_check_domain_association(a0: u64, a1: ForeignFutureCompleteRustBuffer, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_PrfProvider.route(a0);
    let f = inline.r#check_domain_association;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_PrfProvider_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_PrfProvider.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_PrfProvider: VTableCallbackInterfacePrfProvider = VTableCallbackInterfacePrfProvider {
r#derive_seeds: proxy_PrfProvider_derive_seeds,
r#is_supported: proxy_PrfProvider_is_supported,
r#create_passkey: proxy_PrfProvider_create_passkey,
r#check_domain_association: proxy_PrfProvider_check_domain_association,
r#uniffi_free: proxy_PrfProvider_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_PrfProvider(ep: u64, inline: *const VTableCallbackInterfacePrfProvider) -> *const VTableCallbackInterfacePrfProvider {
    probe_endpoints();
    SLOTS_PrfProvider.install(endpoint(ep), *inline);
    &PROXY_PrfProvider
}
static SLOTS_RestClient: Slots<VTableCallbackInterfaceRestClient> = Slots::new();
unsafe extern "C" fn proxy_RestClient_get_request(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_RestClient.route(a0);
    let f = inline.r#get_request;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_RestClient_post_request(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: RustBuffer, a4: ForeignFutureCompleteRustBuffer, a5: u64, a6: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_RestClient.route(a0);
    let f = inline.r#post_request;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5, a6);
    }
    let (complete, data) = (a4, a5);
    let input = Transfer((a0,a1,a2,a3,a4,a5,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,a5,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, a5, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_RestClient_delete_request(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: RustBuffer, a4: ForeignFutureCompleteRustBuffer, a5: u64, a6: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_RestClient.route(a0);
    let f = inline.r#delete_request;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5, a6);
    }
    let (complete, data) = (a4, a5);
    let input = Transfer((a0,a1,a2,a3,a4,a5,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,a5,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, a5, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_RestClient_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_RestClient.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_RestClient: VTableCallbackInterfaceRestClient = VTableCallbackInterfaceRestClient {
r#get_request: proxy_RestClient_get_request,
r#post_request: proxy_RestClient_post_request,
r#delete_request: proxy_RestClient_delete_request,
r#uniffi_free: proxy_RestClient_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_RestClient(ep: u64, inline: *const VTableCallbackInterfaceRestClient) -> *const VTableCallbackInterfaceRestClient {
    probe_endpoints();
    SLOTS_RestClient.install(endpoint(ep), *inline);
    &PROXY_RestClient
}
static SLOTS_SessionStore: Slots<VTableCallbackInterfaceSessionStore> = Slots::new();
unsafe extern "C" fn proxy_SessionStore_get_session(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_SessionStore.route(a0);
    let f = inline.r#get_session;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_SessionStore_set_session(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteVoid, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_SessionStore.route(a0);
    let f = inline.r#set_session;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_SessionStore_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_SessionStore.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_SessionStore: VTableCallbackInterfaceSessionStore = VTableCallbackInterfaceSessionStore {
r#get_session: proxy_SessionStore_get_session,
r#set_session: proxy_SessionStore_set_session,
r#uniffi_free: proxy_SessionStore_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_SessionStore(ep: u64, inline: *const VTableCallbackInterfaceSessionStore) -> *const VTableCallbackInterfaceSessionStore {
    probe_endpoints();
    SLOTS_SessionStore.install(endpoint(ep), *inline);
    &PROXY_SessionStore
}
static SLOTS_Storage: Slots<VTableCallbackInterfaceStorage> = Slots::new();
unsafe extern "C" fn proxy_Storage_delete_cached_item(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#delete_cached_item;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_cached_item(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_cached_item;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_set_cached_item(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteVoid, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#set_cached_item;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_list_payments(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#list_payments;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_apply_payment_update(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteI8, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#apply_payment_update;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructI8 = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_insert_payment_metadata(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteVoid, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#insert_payment_metadata;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_payment_by_id(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_payment_by_id;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_payment_by_invoice(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_payment_by_invoice;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_payments_by_parent_ids(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_payments_by_parent_ids;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_add_deposit(a0: u64, a1: RustBuffer, a2: u32, a3: u64, a4: i8, a5: ForeignFutureCompleteVoid, a6: u64, a7: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#add_deposit;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5, a6, a7);
    }
    let (complete, data) = (a5, a6);
    let input = Transfer((a0,a1,a2,a3,a4,a5,a6,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,a5,a6,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, a5, a6, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_delete_deposit(a0: u64, a1: RustBuffer, a2: u32, a3: ForeignFutureCompleteVoid, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#delete_deposit;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_list_deposits(a0: u64, a1: ForeignFutureCompleteRustBuffer, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#list_deposits;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_update_deposit(a0: u64, a1: RustBuffer, a2: u32, a3: RustBuffer, a4: ForeignFutureCompleteVoid, a5: u64, a6: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#update_deposit;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5, a6);
    }
    let (complete, data) = (a4, a5);
    let input = Transfer((a0,a1,a2,a3,a4,a5,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,a5,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, a5, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_list_watched_deposit_addresses(a0: u64, a1: ForeignFutureCompleteRustBuffer, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#list_watched_deposit_addresses;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_update_watched_deposit_address(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteVoid, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#update_watched_deposit_address;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_list_leaf_recoveries(a0: u64, a1: ForeignFutureCompleteRustBuffer, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#list_leaf_recoveries;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_update_leaf_recovery(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#update_leaf_recovery;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_set_lnurl_metadata(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#set_lnurl_metadata;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_list_contacts(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#list_contacts;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_contact(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_contact;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_insert_contact(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#insert_contact;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_delete_contact(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#delete_contact;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_set_cross_chain_swap(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#set_cross_chain_swap;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_cross_chain_swap(a0: u64, a1: RustBuffer, a2: RustBuffer, a3: ForeignFutureCompleteRustBuffer, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_cross_chain_swap;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_list_active_cross_chain_swaps(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#list_active_cross_chain_swaps;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_add_outgoing_change(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteU64, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#add_outgoing_change;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructU64 = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_complete_outgoing_sync(a0: u64, a1: RustBuffer, a2: u64, a3: ForeignFutureCompleteVoid, a4: u64, a5: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#complete_outgoing_sync;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4, a5);
    }
    let (complete, data) = (a3, a4);
    let input = Transfer((a0,a1,a2,a3,a4,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,a4,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, a4, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_pending_outgoing_changes(a0: u64, a1: u32, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_pending_outgoing_changes;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_last_revision(a0: u64, a1: ForeignFutureCompleteU64, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_last_revision;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructU64 = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_insert_incoming_records(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#insert_incoming_records;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_delete_incoming_record(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#delete_incoming_record;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_incoming_records(a0: u64, a1: u32, a2: ForeignFutureCompleteRustBuffer, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_incoming_records;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_get_latest_outgoing_change(a0: u64, a1: ForeignFutureCompleteRustBuffer, a2: u64, a3: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#get_latest_outgoing_change;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3);
    }
    let (complete, data) = (a1, a2);
    let input = Transfer((a0,a1,a2,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructRustBuffer = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_update_record_from_incoming(a0: u64, a1: RustBuffer, a2: ForeignFutureCompleteVoid, a3: u64, a4: *mut ForeignFuture) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    let f = inline.r#update_record_from_incoming;
    if ep.on_owner_thread() {
        return f(a0, a1, a2, a3, a4);
    }
    let (complete, data) = (a2, a3);
    let input = Transfer((a0,a1,a2,a3,));
    ep.push(Job::with_abandon(
        move || {
            let (a0,a1,a2,a3,) = input.take();
            // Only its address is passed: nothing reads or writes it, and
            // its function pointer field can't be zero-initialized.
            let mut scratch = std::mem::MaybeUninit::<ForeignFuture>::zeroed();
            unsafe { f(a0, a1, a2, a3, scratch.as_mut_ptr()) };
        },
        move || {
            warn_dropped();
            let mut result: ForeignFutureStructVoid = unsafe { std::mem::zeroed() };
            result.r#call_status.code = CALL_UNEXPECTED_ERROR;
            unsafe { complete(data, result) };
        },
    ));
}
unsafe extern "C" fn proxy_Storage_uniffi_free(a0: u64) -> () {
    let (ep, inline) = SLOTS_Storage.route(a0);
    uniffi_dispatch_handle_release(a0);
    let f = inline.r#uniffi_free;
    if ep.on_owner_thread() {
        return f(a0);
    }
    ep.push(Job::with_abandon(move || unsafe { f(a0) }, warn_dropped));
}
static PROXY_Storage: VTableCallbackInterfaceStorage = VTableCallbackInterfaceStorage {
r#delete_cached_item: proxy_Storage_delete_cached_item,
r#get_cached_item: proxy_Storage_get_cached_item,
r#set_cached_item: proxy_Storage_set_cached_item,
r#list_payments: proxy_Storage_list_payments,
r#apply_payment_update: proxy_Storage_apply_payment_update,
r#insert_payment_metadata: proxy_Storage_insert_payment_metadata,
r#get_payment_by_id: proxy_Storage_get_payment_by_id,
r#get_payment_by_invoice: proxy_Storage_get_payment_by_invoice,
r#get_payments_by_parent_ids: proxy_Storage_get_payments_by_parent_ids,
r#add_deposit: proxy_Storage_add_deposit,
r#delete_deposit: proxy_Storage_delete_deposit,
r#list_deposits: proxy_Storage_list_deposits,
r#update_deposit: proxy_Storage_update_deposit,
r#list_watched_deposit_addresses: proxy_Storage_list_watched_deposit_addresses,
r#update_watched_deposit_address: proxy_Storage_update_watched_deposit_address,
r#list_leaf_recoveries: proxy_Storage_list_leaf_recoveries,
r#update_leaf_recovery: proxy_Storage_update_leaf_recovery,
r#set_lnurl_metadata: proxy_Storage_set_lnurl_metadata,
r#list_contacts: proxy_Storage_list_contacts,
r#get_contact: proxy_Storage_get_contact,
r#insert_contact: proxy_Storage_insert_contact,
r#delete_contact: proxy_Storage_delete_contact,
r#set_cross_chain_swap: proxy_Storage_set_cross_chain_swap,
r#get_cross_chain_swap: proxy_Storage_get_cross_chain_swap,
r#list_active_cross_chain_swaps: proxy_Storage_list_active_cross_chain_swaps,
r#add_outgoing_change: proxy_Storage_add_outgoing_change,
r#complete_outgoing_sync: proxy_Storage_complete_outgoing_sync,
r#get_pending_outgoing_changes: proxy_Storage_get_pending_outgoing_changes,
r#get_last_revision: proxy_Storage_get_last_revision,
r#insert_incoming_records: proxy_Storage_insert_incoming_records,
r#delete_incoming_record: proxy_Storage_delete_incoming_record,
r#get_incoming_records: proxy_Storage_get_incoming_records,
r#get_latest_outgoing_change: proxy_Storage_get_latest_outgoing_change,
r#update_record_from_incoming: proxy_Storage_update_record_from_incoming,
r#uniffi_free: proxy_Storage_uniffi_free,
};
#[no_mangle]
/// # Safety
/// `ep` must be the calling isolate's endpoint, and `inline` its vtable of
/// callbacks that run inline on that isolate's thread.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_install_Storage(ep: u64, inline: *const VTableCallbackInterfaceStorage) -> *const VTableCallbackInterfaceStorage {
    probe_endpoints();
    SLOTS_Storage.install(endpoint(ep), *inline);
    &PROXY_Storage
}
static FREE_BitcoinChainService: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_BitcoinChainService(token: usize) {
    let free = FREE_BitcoinChainService.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `BitcoinChainService` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_BitcoinChainService(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_BitcoinChainService.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `BitcoinChainService` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_BitcoinChainService(token: *mut c_void) {
    reap(token as usize, free_BitcoinChainService);
}
static FREE_BreezSdk: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_BreezSdk(token: usize) {
    let free = FREE_BreezSdk.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `BreezSdk` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_BreezSdk(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_BreezSdk.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `BreezSdk` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_BreezSdk(token: *mut c_void) {
    reap(token as usize, free_BreezSdk);
}
static FREE_BridgingClient: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_BridgingClient(token: usize) {
    let free = FREE_BridgingClient.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `BridgingClient` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_BridgingClient(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_BridgingClient.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `BridgingClient` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_BridgingClient(token: *mut c_void) {
    reap(token as usize, free_BridgingClient);
}
static FREE_CpfpSigner: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_CpfpSigner(token: usize) {
    let free = FREE_CpfpSigner.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `CpfpSigner` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_CpfpSigner(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_CpfpSigner.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `CpfpSigner` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_CpfpSigner(token: *mut c_void) {
    reap(token as usize, free_CpfpSigner);
}
static FREE_ExternalBreezSigner: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ExternalBreezSigner(token: usize) {
    let free = FREE_ExternalBreezSigner.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ExternalBreezSigner` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_ExternalBreezSigner(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_ExternalBreezSigner.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ExternalBreezSigner` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_ExternalBreezSigner(token: *mut c_void) {
    reap(token as usize, free_ExternalBreezSigner);
}
static FREE_ExternalSigningSigner: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ExternalSigningSigner(token: usize) {
    let free = FREE_ExternalSigningSigner.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ExternalSigningSigner` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_ExternalSigningSigner(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_ExternalSigningSigner.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ExternalSigningSigner` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_ExternalSigningSigner(token: *mut c_void) {
    reap(token as usize, free_ExternalSigningSigner);
}
static FREE_ExternalSparkSigner: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ExternalSparkSigner(token: usize) {
    let free = FREE_ExternalSparkSigner.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ExternalSparkSigner` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_ExternalSparkSigner(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_ExternalSparkSigner.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ExternalSparkSigner` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_ExternalSparkSigner(token: *mut c_void) {
    reap(token as usize, free_ExternalSparkSigner);
}
static FREE_FiatService: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_FiatService(token: usize) {
    let free = FREE_FiatService.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `FiatService` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_FiatService(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_FiatService.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `FiatService` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_FiatService(token: *mut c_void) {
    reap(token as usize, free_FiatService);
}
static FREE_PasskeyClient: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_PasskeyClient(token: usize) {
    let free = FREE_PasskeyClient.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `PasskeyClient` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_PasskeyClient(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_PasskeyClient.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `PasskeyClient` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_PasskeyClient(token: *mut c_void) {
    reap(token as usize, free_PasskeyClient);
}
static FREE_PasskeyLabels: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_PasskeyLabels(token: usize) {
    let free = FREE_PasskeyLabels.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `PasskeyLabels` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_PasskeyLabels(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_PasskeyLabels.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `PasskeyLabels` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_PasskeyLabels(token: *mut c_void) {
    reap(token as usize, free_PasskeyLabels);
}
static FREE_PaymentObserver: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_PaymentObserver(token: usize) {
    let free = FREE_PaymentObserver.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `PaymentObserver` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_PaymentObserver(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_PaymentObserver.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `PaymentObserver` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_PaymentObserver(token: *mut c_void) {
    reap(token as usize, free_PaymentObserver);
}
static FREE_PrfProvider: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_PrfProvider(token: usize) {
    let free = FREE_PrfProvider.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `PrfProvider` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_PrfProvider(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_PrfProvider.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `PrfProvider` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_PrfProvider(token: *mut c_void) {
    reap(token as usize, free_PrfProvider);
}
static FREE_ResolvedStores: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ResolvedStores(token: usize) {
    let free = FREE_ResolvedStores.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ResolvedStores` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_ResolvedStores(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_ResolvedStores.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ResolvedStores` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_ResolvedStores(token: *mut c_void) {
    reap(token as usize, free_ResolvedStores);
}
static FREE_RestClient: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_RestClient(token: usize) {
    let free = FREE_RestClient.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `RestClient` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_RestClient(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_RestClient.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `RestClient` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_RestClient(token: *mut c_void) {
    reap(token as usize, free_RestClient);
}
static FREE_SdkBuilder: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_SdkBuilder(token: usize) {
    let free = FREE_SdkBuilder.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `SdkBuilder` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_SdkBuilder(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_SdkBuilder.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `SdkBuilder` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_SdkBuilder(token: *mut c_void) {
    reap(token as usize, free_SdkBuilder);
}
static FREE_SdkContext: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_SdkContext(token: usize) {
    let free = FREE_SdkContext.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `SdkContext` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_SdkContext(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_SdkContext.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `SdkContext` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_SdkContext(token: *mut c_void) {
    reap(token as usize, free_SdkContext);
}
static FREE_SessionStore: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_SessionStore(token: usize) {
    let free = FREE_SessionStore.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `SessionStore` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_SessionStore(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_SessionStore.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `SessionStore` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_SessionStore(token: *mut c_void) {
    reap(token as usize, free_SessionStore);
}
static FREE_Storage: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_Storage(token: usize) {
    let free = FREE_Storage.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `Storage` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_Storage(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_Storage.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `Storage` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_Storage(token: *mut c_void) {
    reap(token as usize, free_Storage);
}
static FREE_StorageBackend: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_StorageBackend(token: usize) {
    let free = FREE_StorageBackend.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `StorageBackend` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_StorageBackend(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_StorageBackend.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `StorageBackend` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_StorageBackend(token: *mut c_void) {
    reap(token as usize, free_StorageBackend);
}
static FREE_TokenIssuer: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_TokenIssuer(token: usize) {
    let free = FREE_TokenIssuer.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)>(free);
        let mut status: RustCallStatus = std::mem::zeroed();
        free(token as *const std::ffi::c_void, &mut status);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `TokenIssuer` free function.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_set_free_TokenIssuer(free: unsafe extern "C" fn(*const std::ffi::c_void, *mut RustCallStatus)) {
    FREE_TokenIssuer.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `TokenIssuer` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_breez_sdk_spark_finalize_TokenIssuer(token: *mut c_void) {
    reap(token as usize, free_TokenIssuer);
}
static FREE_ffi_breez_sdk_spark_rust_future_free_i8: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ffi_breez_sdk_spark_rust_future_free_i8(token: usize) {
    let free = FREE_ffi_breez_sdk_spark_rust_future_free_i8.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(u64)>(free);
        free(token as u64);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ffi_breez_sdk_spark_rust_future_free_i8` free function.
pub unsafe extern "C" fn uniffi_relay_set_ffi_breez_sdk_spark_rust_future_free_i8(free: unsafe extern "C" fn(u64)) {
    FREE_ffi_breez_sdk_spark_rust_future_free_i8.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ffi_breez_sdk_spark_rust_future_free_i8` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_finalize_ffi_breez_sdk_spark_rust_future_free_i8(token: *mut c_void) {
    reap(token as usize, free_ffi_breez_sdk_spark_rust_future_free_i8);
}
static FREE_ffi_breez_sdk_spark_rust_future_free_u32: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ffi_breez_sdk_spark_rust_future_free_u32(token: usize) {
    let free = FREE_ffi_breez_sdk_spark_rust_future_free_u32.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(u64)>(free);
        free(token as u64);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ffi_breez_sdk_spark_rust_future_free_u32` free function.
pub unsafe extern "C" fn uniffi_relay_set_ffi_breez_sdk_spark_rust_future_free_u32(free: unsafe extern "C" fn(u64)) {
    FREE_ffi_breez_sdk_spark_rust_future_free_u32.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ffi_breez_sdk_spark_rust_future_free_u32` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_finalize_ffi_breez_sdk_spark_rust_future_free_u32(token: *mut c_void) {
    reap(token as usize, free_ffi_breez_sdk_spark_rust_future_free_u32);
}
static FREE_ffi_breez_sdk_spark_rust_future_free_u64: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ffi_breez_sdk_spark_rust_future_free_u64(token: usize) {
    let free = FREE_ffi_breez_sdk_spark_rust_future_free_u64.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(u64)>(free);
        free(token as u64);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ffi_breez_sdk_spark_rust_future_free_u64` free function.
pub unsafe extern "C" fn uniffi_relay_set_ffi_breez_sdk_spark_rust_future_free_u64(free: unsafe extern "C" fn(u64)) {
    FREE_ffi_breez_sdk_spark_rust_future_free_u64.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ffi_breez_sdk_spark_rust_future_free_u64` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_finalize_ffi_breez_sdk_spark_rust_future_free_u64(token: *mut c_void) {
    reap(token as usize, free_ffi_breez_sdk_spark_rust_future_free_u64);
}
static FREE_ffi_breez_sdk_spark_rust_future_free_pointer: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ffi_breez_sdk_spark_rust_future_free_pointer(token: usize) {
    let free = FREE_ffi_breez_sdk_spark_rust_future_free_pointer.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(u64)>(free);
        free(token as u64);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ffi_breez_sdk_spark_rust_future_free_pointer` free function.
pub unsafe extern "C" fn uniffi_relay_set_ffi_breez_sdk_spark_rust_future_free_pointer(free: unsafe extern "C" fn(u64)) {
    FREE_ffi_breez_sdk_spark_rust_future_free_pointer.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ffi_breez_sdk_spark_rust_future_free_pointer` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_finalize_ffi_breez_sdk_spark_rust_future_free_pointer(token: *mut c_void) {
    reap(token as usize, free_ffi_breez_sdk_spark_rust_future_free_pointer);
}
static FREE_ffi_breez_sdk_spark_rust_future_free_rust_buffer: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ffi_breez_sdk_spark_rust_future_free_rust_buffer(token: usize) {
    let free = FREE_ffi_breez_sdk_spark_rust_future_free_rust_buffer.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(u64)>(free);
        free(token as u64);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ffi_breez_sdk_spark_rust_future_free_rust_buffer` free function.
pub unsafe extern "C" fn uniffi_relay_set_ffi_breez_sdk_spark_rust_future_free_rust_buffer(free: unsafe extern "C" fn(u64)) {
    FREE_ffi_breez_sdk_spark_rust_future_free_rust_buffer.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ffi_breez_sdk_spark_rust_future_free_rust_buffer` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_finalize_ffi_breez_sdk_spark_rust_future_free_rust_buffer(token: *mut c_void) {
    reap(token as usize, free_ffi_breez_sdk_spark_rust_future_free_rust_buffer);
}
static FREE_ffi_breez_sdk_spark_rust_future_free_void: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe fn free_ffi_breez_sdk_spark_rust_future_free_void(token: usize) {
    let free = FREE_ffi_breez_sdk_spark_rust_future_free_void.load(Ordering::Acquire);
    if free != 0 {
        let free = std::mem::transmute::<usize, unsafe extern "C" fn(u64)>(free);
        free(token as u64);
    }
}
#[no_mangle]
/// # Safety
/// `free` must be UniFFI's `ffi_breez_sdk_spark_rust_future_free_void` free function.
pub unsafe extern "C" fn uniffi_relay_set_ffi_breez_sdk_spark_rust_future_free_void(free: unsafe extern "C" fn(u64)) {
    FREE_ffi_breez_sdk_spark_rust_future_free_void.store(free as usize, Ordering::Release);
    reaper();
}
#[no_mangle]
/// # Safety
/// `token` must be a `ffi_breez_sdk_spark_rust_future_free_void` that Dart owns and no longer uses.
pub unsafe extern "C" fn uniffi_relay_finalize_ffi_breez_sdk_spark_rust_future_free_void(token: *mut c_void) {
    reap(token as usize, free_ffi_breez_sdk_spark_rust_future_free_void);
}
}
