use std::{ffi::c_void, time::Duration};

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(
        when: u64,
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

pub(crate) fn after(delay: Duration, callback: Box<dyn FnOnce() + Send>) {
    extern "C" fn invoke(context: *mut c_void) {
        let callback = unsafe { Box::from_raw(context.cast::<Box<dyn FnOnce() + Send>>()) };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback)).is_err() {
            eprintln!("Agent Halo power callback panicked");
        }
    }

    let nanoseconds = delay.as_nanos().min(i64::MAX as u128) as i64;
    let context = Box::into_raw(Box::new(callback)).cast();
    // libSystem exports the main queue used by dispatch_get_main_queue().
    unsafe {
        dispatch_after_f(
            dispatch_time(0, nanoseconds),
            &raw const _dispatch_main_q,
            context,
            invoke,
        );
    }
}
