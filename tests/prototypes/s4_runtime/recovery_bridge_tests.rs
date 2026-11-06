extern crate s4_runtime;
use s4_runtime::recovery::{Backend, RecoveryLane, State, Step};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    ffi::CString,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
struct Counting;
static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l)
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;
#[repr(C)]
struct ResultC {
    serial: u64,
    kind: i32,
    error: i32,
}
#[repr(C)]
struct HandleC {
    context: *mut core::ffi::c_void,
    generation: u64,
}
extern "C" {
    fn alpha_owner_setup(path: *const i8, scenario: u32, out: *mut HandleC) -> i32;
    fn alpha_owner_begin(handle: *const HandleC, out: *mut ResultC);
    fn alpha_owner_advance(handle: *const HandleC, serial: u64, out: *mut ResultC);
    fn alpha_owner_repeat_failure(count: u32);
    fn alpha_owner_clear_fault();
    fn alpha_owner_check_gate();
    fn alpha_owner_pending() -> i32;
    fn alpha_owner_restore_budget();
    fn alpha_owner_finish(handle: *const HandleC) -> i32;
}
struct RealBackend {
    handle: HandleC,
}
// The context is static in C; the scoped initiator and controller never call it
// concurrently. No C call retains a pointer into these borrowed Rust ABI values.
unsafe impl Send for RealBackend {}
impl RealBackend {
    fn finish(self) -> i32 {
        unsafe { alpha_owner_finish(&self.handle) }
    }
}
fn decode(r: ResultC) -> Step {
    match r.kind {
        0 => Step::Untouched(r.error),
        1 => Step::Owned {
            serial: r.serial,
            error: if r.error == 0 { None } else { Some(r.error) },
        },
        2 => Step::Verified,
        _ => panic!("invalid C ownership outcome"),
    }
}
impl Backend for RealBackend {
    fn begin(&mut self) -> Step {
        let mut r = ResultC {
            serial: 0,
            kind: -1,
            error: 0,
        };
        unsafe { alpha_owner_begin(&self.handle, &mut r) };
        decode(r)
    }
    fn advance(&mut self, serial: u64) -> Step {
        let mut r = ResultC {
            serial: 0,
            kind: -1,
            error: 0,
        };
        unsafe { alpha_owner_advance(&self.handle, serial, &mut r) };
        decode(r)
    }
}
// Capacity and identity checks are core tests, separate from real-image evidence.
#[derive(Debug)]
struct Idle;
impl Backend for Idle {
    fn begin(&mut self) -> Step {
        panic!("unstarted reservation must not run")
    }
    fn advance(&mut self, _: u64) -> Step {
        panic!("unstarted reservation must not run")
    }
}
struct Finite {
    serial: u64,
    left: u8,
}
impl Backend for Finite {
    fn begin(&mut self) -> Step {
        Step::Owned {
            serial: self.serial,
            error: None,
        }
    }
    fn advance(&mut self, serial: u64) -> Step {
        assert_eq!(serial, self.serial);
        self.left -= 1;
        if self.left == 0 {
            Step::Verified
        } else {
            Step::Owned {
                serial,
                error: None,
            }
        }
    }
}
fn core_reservations() {
    let mut a = RecoveryLane::<Idle, 2>::try_new(2).unwrap();
    let mut b = RecoveryLane::<Idle, 2>::try_new(2).unwrap();
    let one = a.reserve(Idle).unwrap();
    let two = a.reserve(Idle).unwrap();
    assert!(a.reserve(Idle).is_err());
    assert!(b.view(one).is_none());
    assert!(a.cancel_unstarted(one).is_some());
    let new = a.reserve(Idle).unwrap();
    assert!(!a.notify(one));
    assert!(a.notify(new));
    assert!(a.retire(new).is_none());
    a.cancel_unstarted(new).unwrap();
    a.cancel_unstarted(two).unwrap();
    let q = b.reserve(Idle).unwrap();
    b.cancel_unstarted(q).unwrap();
    let mut fair = RecoveryLane::<Finite, 2>::try_new(2).unwrap();
    let x = fair
        .reserve(Finite {
            serial: 10,
            left: 2,
        })
        .ok()
        .unwrap();
    let y = fair
        .reserve(Finite {
            serial: 11,
            left: 2,
        })
        .ok()
        .unwrap();
    checked(|| {
        fair.start(x, 0).unwrap();
        fair.start(y, 0).unwrap();
        assert_eq!(fair.poll_one(0), Some(x));
        assert_eq!(fair.poll_one(0), Some(y));
        assert_eq!(fair.poll_one(0), Some(x));
        assert_eq!(fair.poll_one(0), Some(y));
        fair.retire(x).unwrap();
        fair.retire(y).unwrap();
    });
}
fn checked<T>(f: impl FnOnce() -> T) -> T {
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    COUNTING.store(true, Ordering::Relaxed);
    let out = f();
    COUNTING.store(false, Ordering::Relaxed);
    assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), before);
    out
}
fn main() {
    core_reservations();
    let args: Vec<_> = std::env::args().collect();
    assert_eq!(args.len(), 3);
    let scenario: u32 = args[2].parse().unwrap();
    let path = CString::new(args[1].as_bytes()).unwrap();
    let mut handle = HandleC {
        context: std::ptr::null_mut(),
        generation: 0,
    };
    assert_eq!(
        unsafe { alpha_owner_setup(path.as_ptr(), scenario, &mut handle) },
        0
    );
    let mut root = RecoveryLane::<RealBackend, 2>::try_new(2).unwrap();
    let mut id = root.reserve(RealBackend { handle }).ok().unwrap();
    // Initiator is a real host thread; root storage remains in the mount/controller.
    std::thread::scope(|scope| {
        let lane = &mut root;
        scope
            .spawn(move || {
                checked(|| lane.start(id, 0).unwrap());
            })
            .join()
            .unwrap();
    });
    if scenario == 3 {
        assert!(matches!(root.view(id).unwrap().state, State::Untouched(_)));
        let backend = root.retire(id).unwrap();
        unsafe { alpha_owner_restore_budget() };
        id = root.reserve(backend).ok().unwrap();
        checked(|| root.start(id, 0).unwrap());
    }
    // Losing this request observation has no Drop path to the backend or runtime slot.
    let observer = id;
    let _ = observer;
    assert!(root.retire(id).is_none());
    assert_eq!(unsafe { alpha_owner_pending() }, 1);
    unsafe { alpha_owner_check_gate() };
    let initial = root.view(id).unwrap();
    if initial.first_error.is_some() {
        assert_eq!(root.next_deadline(), Some(2));
        checked(|| {
            for _ in 0..100 {
                assert!(root.poll_one(0).is_none());
                assert!(root.poll_one(1).is_none());
            }
        });
        assert_eq!(root.view(id).unwrap().attempts, 1);
    }
    if scenario == 1 {
        unsafe { alpha_owner_repeat_failure(12) }
    } else {
        unsafe { alpha_owner_clear_fault() }
    }
    let mut ticks = 0;
    let origin = std::time::Instant::now();
    for _ in 0..100 {
        let mut now = origin.elapsed().as_millis() as u64;
        if let Some(until) = root.next_deadline() {
            if now < until {
                std::thread::sleep(std::time::Duration::from_millis(until - now));
                now = origin.elapsed().as_millis() as u64;
            }
        }
        if root.view(id).unwrap().state == State::Verified {
            break;
        }
        checked(|| {
            if root.poll_one(now).is_some() {
                ticks += 1;
            }
        });
        if root.view(id).unwrap().state != State::Verified {
            assert_eq!(root.active(), 1);
            assert!(root.retire(id).is_none());
            unsafe { alpha_owner_check_gate() };
        }
    }
    let view = root.view(id).unwrap();
    assert_eq!(root.view(id), Some(view));
    assert_eq!(view.state, State::Verified);
    assert_eq!(
        view.first_error,
        if scenario == 3 || scenario == 4 {
            None
        } else {
            Some(5)
        }
    );
    let retired = root.retire(id).unwrap();
    assert!(!root.notify(id));
    assert_eq!(root.active(), 0);
    assert_eq!(retired.finish(), 0);
    println!("PASS_REAL_C_RUST_OWNER scenario={scenario} dispatches={ticks} measured_Rust_allocations=0 lane_bytes={} first_error={:?}",std::mem::size_of::<RecoveryLane<RealBackend,2>>(),view.first_error);
}
