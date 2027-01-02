//! QuickJS runtime related types.

use super::{
    opaque::RuntimeOpaque, raw::RawRuntime, CanCompileStrings, DateNowHandler,
    DeferredPropertyHandler, DynamicImportHandler, InterruptHandler, MemoryUsage, PromiseHook,
    RejectionTracker, TimeZoneOffsetHandler,
};
use crate::allocator::Allocator;
#[cfg(feature = "loader")]
use crate::loader::{Loader, Resolver};
use crate::{qjs, Ctx, Mut, Promise, Ref, Result, Value, Weak};
use alloc::{ffi::CString, vec::Vec};
use core::{ptr::NonNull, result::Result as StdResult};
#[cfg(feature = "parallel")]
use std::sync::mpsc::{self, Sender};

/// A weak handle to the runtime.
///
/// Holding onto this struct does not prevent the runtime from being dropped.
#[derive(Clone)]
pub struct WeakRuntime {
    inner: Weak<Mut<RawRuntime>>,
    /// The raw runtime pointer, kept alongside the lock-protected value so a
    /// nested context can be created while the current thread already holds
    /// the runtime lock.
    raw: usize,
    #[cfg(feature = "parallel")]
    pending_free: Sender<crate::context::owner::OwnedContext>,
}

impl WeakRuntime {
    pub fn try_ref(&self) -> Option<Runtime> {
        self.inner.upgrade().map(|inner| Runtime {
            inner,
            raw: self.raw,
            #[cfg(feature = "parallel")]
            pending_free: self.pending_free.clone(),
        })
    }
}

/// QuickJS runtime, entry point of the library.
#[derive(Clone)]
pub struct Runtime {
    pub(crate) inner: Ref<Mut<RawRuntime>>,
    /// The raw runtime pointer, copied at construction. `Runtime` keeps it as
    /// a `usize` so the struct stays `Send + Sync` under the `parallel`
    /// feature; [`Runtime::raw_runtime`] casts it back.
    raw: usize,
    #[cfg(feature = "parallel")]
    pub(crate) pending_free: Sender<crate::context::owner::OwnedContext>,
}

impl PartialEq for Runtime {
    fn eq(&self, other: &Self) -> bool {
        Ref::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for Runtime {}

impl Runtime {
    /// Create a new runtime.
    ///
    /// Will generally only fail if not enough memory was available.
    ///
    /// # Features
    /// *If the `"rust-alloc"` feature is enabled the Rust's global allocator will be used in favor of libc's one.*
    pub fn new() -> Result<Self> {
        let opaque = RuntimeOpaque::new();
        #[cfg(feature = "parallel")]
        let (pending_free, pending_free_recv) = mpsc::channel();
        let rt = unsafe {
            RawRuntime::new(
                opaque,
                #[cfg(feature = "parallel")]
                pending_free_recv,
            )?
        };
        let raw = rt.rt.as_ptr() as usize;
        Ok(Self {
            inner: Ref::new(Mut::new(rt)),
            raw,
            #[cfg(feature = "parallel")]
            pending_free,
        })
    }

    /// Create a new runtime using specified allocator
    ///
    /// Will generally only fail if not enough memory was available.
    pub fn new_with_alloc<A>(allocator: A) -> Result<Self>
    where
        A: Allocator + 'static,
    {
        let opaque = RuntimeOpaque::new();
        #[cfg(feature = "parallel")]
        let (pending_free, pending_free_recv) = mpsc::channel();
        let rt = unsafe {
            RawRuntime::new_with_allocator(
                opaque,
                allocator,
                #[cfg(feature = "parallel")]
                pending_free_recv,
            )?
        };
        let raw = rt.rt.as_ptr() as usize;
        Ok(Self {
            inner: Ref::new(Mut::new(rt)),
            raw,
            #[cfg(feature = "parallel")]
            pending_free,
        })
    }

    /// The raw runtime pointer, valid for as long as this handle is alive.
    ///
    /// Used when the current thread already holds the runtime lock (a live
    /// [`Ctx`](crate::Ctx)) and a nested context must be created without
    /// taking the lock again. The lock guard the caller holds keeps the
    /// runtime alive and exclusive.
    pub(crate) fn raw_runtime(&self) -> NonNull<qjs::JSRuntime> {
        // SAFETY: `raw` was captured from the live `RawRuntime::rt` when this
        // runtime was constructed, and the runtime owns that pointer for as
        // long as `self` exists.
        unsafe { NonNull::new_unchecked(self.raw as *mut qjs::JSRuntime) }
    }

    /// Get weak ref to runtime
    pub fn weak(&self) -> WeakRuntime {
        WeakRuntime {
            inner: Ref::downgrade(&self.inner),
            raw: self.raw,
            #[cfg(feature = "parallel")]
            pending_free: self.pending_free.clone(),
        }
    }

    /// Set a closure which is called when a promise is created, resolved, or chained.
    #[inline]
    pub fn set_promise_hook(&self, tracker: Option<PromiseHook>) {
        unsafe {
            self.inner.lock().set_promise_hook(tracker);
        }
    }

    /// Set a closure which is called when a Promise is rejected.
    #[inline]
    pub fn set_host_promise_rejection_tracker(&self, tracker: Option<RejectionTracker>) {
        unsafe {
            self.inner
                .lock()
                .set_host_promise_rejection_tracker(tracker);
        }
    }

    /// Set a closure called when JavaScript evaluates a dynamic `import()`.
    ///
    /// The closure owns the import token and must eventually pass it to
    /// [`Runtime::finish_dynamic_import`].
    #[inline]
    pub fn set_dynamic_import_handler(&self, handler: Option<DynamicImportHandler>) {
        unsafe {
            self.inner.lock().set_dynamic_import_handler(handler);
        }
    }

    /// Finish a dynamic import started by the dynamic import handler.
    ///
    /// Takes ownership of the token and of the module promise or exception.
    pub fn finish_dynamic_import<'js>(
        &self,
        ctx: &Ctx<'js>,
        token: Value<'js>,
        module: StdResult<Promise<'js>, Value<'js>>,
    ) -> Result<()> {
        crate::module::finish_dynamic_import(ctx, token, module)
    }

    /// Set the closure that defines the properties [`Object::defer_prop`](crate::Object::defer_prop)
    /// deferred. It must be set before the first one is deferred.
    #[inline]
    pub fn set_deferred_property_handler(&self, handler: DeferredPropertyHandler) {
        unsafe {
            self.inner.lock().set_deferred_property_handler(handler);
        }
    }

    /// Set a closure which is regularly called by the engine when it is executing code.
    /// If the provided closure returns `true` the interpreter will raise and uncatchable
    /// exception and return control flow to the caller.
    #[inline]
    pub fn set_interrupt_handler(&self, handler: Option<InterruptHandler>) {
        unsafe {
            self.inner.lock().set_interrupt_handler(handler);
        }
    }

    /// Set a closure returning the local time zone offset, in seconds east of
    /// UTC, at a Unix timestamp in milliseconds. A missing closure keeps the
    /// operating system's local time zone.
    /// <https://tc39.es/ecma262/#sec-local-time-zone-adjustment>
    #[inline]
    pub fn set_time_zone_offset_handler(&self, handler: Option<TimeZoneOffsetHandler>) {
        unsafe {
            self.inner.lock().set_time_zone_offset_handler(handler);
        }
    }

    /// Set a closure returning the current time value, a Unix timestamp in
    /// milliseconds, for `Date.now()` and `new Date()`. A missing closure reads
    /// the system clock.
    /// <https://tc39.es/ecma262/#sec-date.now>
    #[inline]
    pub fn set_date_now_handler(&self, handler: Option<DateNowHandler>) {
        unsafe {
            self.inner.lock().set_date_now_handler(handler);
        }
    }

    /// Replace the `Math.random()` state of every context of this runtime, in
    /// creation order, with states derived from `seed`. The same seed gives
    /// the same sequences; an embedder restoring a snapshotted runtime into
    /// several instances passes a fresh seed to each so their sequences
    /// diverge.
    /// <https://tc39.es/ecma262/#sec-math.random>
    #[inline]
    pub fn reseed_random(&self, seed: u64) {
        unsafe {
            self.inner.lock().reseed_random(seed);
        }
    }

    /// Set a closure called before the engine compiles a string from JavaScript
    /// into code (`eval`, the `Function` constructor). The closure may refuse
    /// by raising a JS exception and returning `false`.
    #[inline]
    pub fn set_can_compile_strings(&self, handler: Option<CanCompileStrings>) {
        unsafe {
            self.inner.lock().set_can_compile_strings(handler);
        }
    }

    /// Set the module loader
    #[cfg(feature = "loader")]
    #[cfg_attr(feature = "doc-cfg", doc(cfg(feature = "loader")))]
    pub fn set_loader<R, L>(&self, resolver: R, loader: L)
    where
        R: Resolver + 'static,
        L: Loader + 'static,
    {
        unsafe {
            self.inner.lock().set_loader(resolver, loader);
        }
    }

    /// Set the info of the runtime
    pub fn set_info<S: Into<Vec<u8>>>(&self, info: S) -> Result<()> {
        let string = CString::new(info)?;
        unsafe {
            self.inner.lock().set_info(string);
        }
        Ok(())
    }

    /// Set a limit on the max amount of memory the runtime will use.
    ///
    /// Setting the limit to 0 is equivalent to unlimited memory.
    ///
    /// Note that is a Noop when a custom allocator is being used,
    /// as is the case for the "rust-alloc" or "allocator" features.
    pub fn set_memory_limit(&self, limit: usize) {
        unsafe {
            self.inner.lock().set_memory_limit(limit);
        }
    }

    /// Set a limit on the max size of stack the runtime will use.
    ///
    /// The default is QuickJS's `JS_DEFAULT_STACK_SIZE`, 1 MiB. On `wasm32-unknown-unknown`,
    /// set a limit explicitly (see the README). Limits above 16 MiB are clamped to 16 MiB.
    pub fn set_max_stack_size(&self, limit: usize) {
        unsafe {
            self.inner.lock().set_max_stack_size(limit);
        }
    }

    /// Set a memory threshold for garbage collection.
    pub fn set_gc_threshold(&self, threshold: usize) {
        unsafe {
            self.inner.lock().set_gc_threshold(threshold);
        }
    }

    /// Set debug flags for dumping memory
    pub fn set_dump_flags(&self, flags: u64) {
        unsafe {
            self.inner.lock().set_dump_flags(flags);
        }
    }

    /// Manually run the garbage collection.
    ///
    /// Most of QuickJS values are reference counted and
    /// will automatically free themselves when they have no more
    /// references. The garbage collector is only for collecting
    /// cyclic references.
    pub fn run_gc(&self) {
        unsafe {
            self.inner.lock().run_gc();
        }
    }

    /// Get memory usage stats
    pub fn memory_usage(&self) -> MemoryUsage {
        unsafe { self.inner.lock().memory_usage() }
    }

    /// Test for pending jobs
    ///
    /// Returns true when at least one job is pending.
    #[inline]
    pub fn is_job_pending(&self) -> bool {
        self.inner.lock().is_job_pending()
    }
}

// Since all functions which use runtime are behind a mutex
// sending the runtime to other threads should be fine.
#[cfg(feature = "parallel")]
unsafe impl Send for Runtime {}
#[cfg(feature = "parallel")]
unsafe impl Send for WeakRuntime {}

// Since a global lock needs to be locked for safe use
// using runtime in a sync way should be safe as
// simultaneous accesses is synchronized behind a lock.
#[cfg(feature = "parallel")]
unsafe impl Sync for Runtime {}
#[cfg(feature = "parallel")]
unsafe impl Sync for WeakRuntime {}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn runtime_equality_compares_identity() {
        let runtime = Runtime::new().unwrap();
        let cloned = runtime.clone();
        let other = Runtime::new().unwrap();

        assert!(runtime == cloned);
        assert!(cloned == runtime);
        assert!(runtime != other);
        assert!(runtime == runtime.weak().try_ref().unwrap());
    }

    #[test]
    fn base_runtime() {
        let rt = Runtime::new().unwrap();
        rt.set_info("test runtime").unwrap();
        rt.set_memory_limit(0xFFFF);
        rt.set_gc_threshold(0xFF);
        rt.run_gc();
    }

    // std threads are not available on wasm32-wasip1/wasip2.
    #[cfg_attr(target_arch = "wasm32", ignore)]
    #[test]
    fn set_max_stack_size_above_cap_is_clamped() {
        // 64 MiB of real stack, so the clamped 16 MiB limit is reached first.
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                let rt = Runtime::new().unwrap();
                rt.set_max_stack_size(32 << 20);
                let ctx = crate::Context::full(&rt).unwrap();
                ctx.with(|ctx| {
                    let name = ctx
                        .eval::<std::string::String, _>(
                            "function f() { return f() + 1; } try { f() } catch (e) { e.name }",
                        )
                        .unwrap();
                    assert_eq!(name, "RangeError");
                });
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn set_max_stack_size_large_values() {
        let rt = Runtime::new().unwrap();
        rt.set_max_stack_size(usize::MAX);
        let ctx = crate::Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            ctx.eval::<i32, _>("1 + 1").unwrap();
        });
        rt.set_max_stack_size(isize::MAX as usize);
        ctx.with(|ctx| {
            ctx.eval::<i32, _>("1 + 1").unwrap();
        });
        rt.set_max_stack_size(0);
        ctx.with(|ctx| {
            ctx.eval::<i32, _>("1 + 1").unwrap();
        });
        rt.set_max_stack_size(256 * 1024);
        ctx.with(|ctx| {
            ctx.eval::<i32, _>("1 + 1").unwrap();
        });
    }

    #[test]
    fn context_dropped_while_lock_held() {
        let rt = Runtime::new().unwrap();
        let ctx1 = crate::Context::full(&rt).unwrap();
        let ctx2 = crate::Context::full(&rt).unwrap();

        ctx1.with(|_| {
            drop(ctx2);
        });
    }

    #[test]
    #[cfg(feature = "parallel")]
    fn context_parked_by_other_thread_is_still_freed() {
        use std::sync::{Arc, Barrier};
        use std::{thread, time::Duration};

        let rt = Runtime::new().unwrap();
        let ctx1 = crate::Context::full(&rt).unwrap();
        let ctx2 = crate::Context::full(&rt).unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let barrier_holder = barrier.clone();
        let holder = thread::spawn(move || {
            ctx1.with(|_| {
                barrier_holder.wait();
                thread::sleep(Duration::from_millis(100));
            });
        });

        barrier.wait();
        // The lock is held by the other thread, so this parks rather than
        // freeing. Tearing the runtime down afterwards has to release it;
        // `JS_FreeRuntime` aborts if any context is still alive.
        drop(ctx2);

        holder.join().unwrap();
        drop(rt);
    }
}
