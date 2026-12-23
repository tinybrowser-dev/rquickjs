use crate::{
    class::{self, ffi::VTable, JsClass},
    qjs, Atom, Ctx, Error, JsLifetime, Object, Persistent, Value,
};
use hashbrown::HashMap;

use super::{
    exotic::ExoticMethodsHolder,
    job_error::{Entry as JobErrorEntry, JobError, JobErrors},
    userdata::{UserDataGuard, UserDataMap},
    CanCompileStrings, DateNowHandler, DeferredPropertyHandler, DynamicImportHandler,
    InterruptHandler, PromiseHook, PromiseHookType, RejectionTracker, TimeZoneOffsetHandler,
    UserDataError,
};
use alloc::boxed::Box;
use core::{
    any::{Any, TypeId},
    cell::{Cell, RefCell, UnsafeCell},
    marker::PhantomData,
    ptr,
};

#[cfg(feature = "futures")]
use super::{
    schedular::{Listener, SchedularPoll},
    spawner::Spawner,
};

#[cfg(feature = "futures")]
use core::{future::Future, task::Context};

/// Opaque book keeping data for Rust.
pub(crate) struct RuntimeOpaque<'js> {
    /// Used to carry a panic if a callback triggered one.
    panic: Cell<Option<Box<dyn Any + Send + 'static>>>,

    /// The user provided promise hook, if any.
    promise_hook: UnsafeCell<Option<PromiseHook>>,

    /// The user provided rejection tracker, if any.
    rejection_tracker: UnsafeCell<Option<RejectionTracker>>,

    /// The user provided interrupt handler, if any.
    interrupt_handler: UnsafeCell<Option<InterruptHandler>>,

    /// The user provided local time zone offset handler, if any.
    time_zone_offset_handler: UnsafeCell<Option<TimeZoneOffsetHandler>>,

    /// The user provided current time value handler, if any.
    date_now_handler: UnsafeCell<Option<DateNowHandler>>,

    /// The user provided string compilation handler, if any.
    can_compile_strings: UnsafeCell<Option<CanCompileStrings>>,

    /// The user provided dynamic import handler, if any.
    dynamic_import: UnsafeCell<Option<DynamicImportHandler>>,

    /// The user provided deferred property handler, if any.
    deferred_property: UnsafeCell<Option<DeferredPropertyHandler>>,

    /// The class id for rust classes.
    class_id: qjs::JSClassID,
    /// The class id for rust classes which can be called.
    callable_class_id: qjs::JSClassID,
    exotic_classes: RefCell<HashMap<TypeId, ExoticClass>>,

    userdata: UserDataMap,

    /// Failed-job exceptions, kept in a bounded FIFO until evicted or teardown.
    /// Every access is under the runtime lock.
    job_errors: UnsafeCell<JobErrors>,

    #[cfg(feature = "futures")]
    spawner: Option<UnsafeCell<Spawner>>,

    _marker: PhantomData<&'js ()>,
}

struct ExoticClass {
    id: qjs::JSClassID,
    _methods: ExoticMethodsHolder,
}

impl<'js> RuntimeOpaque<'js> {
    pub fn new() -> Self {
        RuntimeOpaque {
            panic: Cell::new(None),

            promise_hook: UnsafeCell::new(None),

            rejection_tracker: UnsafeCell::new(None),

            interrupt_handler: UnsafeCell::new(None),

            time_zone_offset_handler: UnsafeCell::new(None),

            date_now_handler: UnsafeCell::new(None),

            can_compile_strings: UnsafeCell::new(None),

            dynamic_import: UnsafeCell::new(None),

            deferred_property: UnsafeCell::new(None),

            class_id: qjs::JS_INVALID_CLASS_ID,
            callable_class_id: qjs::JS_INVALID_CLASS_ID,
            exotic_classes: RefCell::new(HashMap::new()),

            userdata: UserDataMap::default(),

            job_errors: UnsafeCell::new(JobErrors::default()),

            _marker: PhantomData,

            #[cfg(feature = "futures")]
            spawner: None,
        }
    }

    #[cfg(feature = "futures")]
    pub fn with_spawner() -> Self {
        let mut this = RuntimeOpaque::new();
        this.spawner = Some(UnsafeCell::new(Spawner::new()));
        this
    }

    pub unsafe fn initialize(&mut self, rt: *mut qjs::JSRuntime) -> Result<(), Error> {
        qjs::JS_NewClassID(rt, (&mut self.class_id) as *mut qjs::JSClassID);
        qjs::JS_NewClassID(rt, (&mut self.callable_class_id) as *mut qjs::JSClassID);

        let class_def = qjs::JSClassDef {
            class_name: c"RustClass".as_ptr().cast(),
            finalizer: Some(class::ffi::class_finalizer),
            gc_mark: Some(class::ffi::class_trace),
            call: None,
            exotic: ptr::null_mut(),
        };

        if 0 != qjs::JS_NewClass(rt, self.class_id, &class_def) {
            return Err(Error::Unknown);
        }

        let class_def = qjs::JSClassDef {
            class_name: c"RustFunction".as_ptr().cast(),
            finalizer: Some(class::ffi::callable_finalizer),
            gc_mark: Some(class::ffi::callable_trace),
            call: Some(class::ffi::call),
            exotic: ptr::null_mut(),
        };

        if 0 != qjs::JS_NewClass(rt, self.callable_class_id, &class_def) {
            return Err(Error::Unknown);
        }

        Ok(())
    }

    pub unsafe fn from_runtime_ptr<'a>(rt: *mut qjs::JSRuntime) -> &'a Self {
        &*(qjs::JS_GetRuntimeOpaque(rt).cast::<Self>())
    }

    #[cfg(feature = "futures")]
    fn spawner(&self) -> &UnsafeCell<Spawner> {
        self.spawner
            .as_ref()
            .expect("tried to use async function in non async runtime")
    }

    #[cfg(feature = "futures")]
    pub unsafe fn push<F>(&self, f: F)
    where
        F: Future<Output = ()>,
    {
        (*self.spawner().get()).push(f)
    }

    #[cfg(feature = "futures")]
    pub fn listen(&self) -> Listener {
        unsafe { (*self.spawner().get()).listen() }
    }

    #[cfg(feature = "futures")]
    pub fn spawner_is_empty(&self) -> bool {
        unsafe { (*self.spawner().get()).is_empty() }
    }

    #[cfg(feature = "futures")]
    pub fn poll(&self, cx: &mut Context) -> SchedularPoll {
        unsafe { (*self.spawner().get()).poll(cx) }
    }

    pub fn insert_userdata<U>(&self, data: U) -> Result<Option<Box<U>>, UserDataError<U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.userdata.insert(data)
    }

    pub fn remove_userdata<U>(&self) -> Result<Option<Box<U>>, UserDataError<()>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.userdata.remove()
    }

    pub fn get_userdata<U>(&self) -> Option<UserDataGuard<U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.userdata.get()
    }

    pub fn set_promise_hook(&self, promise_hook: Option<PromiseHook>) {
        unsafe { (*self.promise_hook.get()) = promise_hook }
    }

    pub fn run_promise_hook<'a>(
        &self,
        ctx: Ctx<'a>,
        type_: PromiseHookType,
        promise: Value<'a>,
        parent: Value<'a>,
    ) {
        unsafe { (*self.promise_hook.get()).as_mut().unwrap()(ctx, type_, promise, parent) }
    }

    pub fn set_rejection_tracker(&self, tracker: Option<RejectionTracker>) {
        unsafe { (*self.rejection_tracker.get()) = tracker }
    }

    pub fn run_rejection_tracker<'a>(
        &self,
        ctx: Ctx<'a>,
        promise: Value<'a>,
        reason: Value<'a>,
        is_handled: bool,
    ) {
        unsafe {
            (*self.rejection_tracker.get()).as_mut().unwrap()(ctx, promise, reason, is_handled)
        }
    }

    pub fn set_dynamic_import_handler(&self, handler: Option<DynamicImportHandler>) {
        unsafe { (*self.dynamic_import.get()) = handler }
    }

    pub fn run_dynamic_import_handler<'a>(
        &self,
        ctx: Ctx<'a>,
        basename: &str,
        specifier: &str,
        attributes: Option<Value<'a>>,
        token: Value<'a>,
    ) {
        unsafe {
            (*self.dynamic_import.get()).as_mut().unwrap()(
                ctx, basename, specifier, attributes, token,
            )
        }
    }

    pub fn set_deferred_property_handler(&self, handler: DeferredPropertyHandler) {
        unsafe { (*self.deferred_property.get()) = Some(handler) }
    }

    pub fn run_deferred_property_handler<'a>(
        &self,
        ctx: Ctx<'a>,
        object: Object<'a>,
        name: Atom<'a>,
        key: u32,
    ) -> Result<(), Error> {
        // The handler can run again before it returns, so it is only borrowed shared.
        let handler = unsafe { (*self.deferred_property.get()).as_ref() };
        handler.unwrap()(ctx, object, name, key)
    }

    pub fn set_interrupt_handler(&self, interupt: Option<InterruptHandler>) {
        unsafe { (*self.interrupt_handler.get()) = interupt }
    }

    pub fn run_interrupt_handler(&self) -> bool {
        unsafe { (*self.interrupt_handler.get()).as_mut().unwrap()() }
    }

    pub fn set_time_zone_offset_handler(&self, handler: Option<TimeZoneOffsetHandler>) {
        unsafe { (*self.time_zone_offset_handler.get()) = handler }
    }

    pub fn set_date_now_handler(&self, handler: Option<DateNowHandler>) {
        unsafe { (*self.date_now_handler.get()) = handler }
    }

    pub fn run_date_now_handler(&self) -> i64 {
        // SAFETY: the FFI trampoline installs this handler only together with a
        // non-null opaque pointer, and QuickJS calls it only while the handler is
        // present.
        unsafe {
            (*self.date_now_handler.get())
                .as_ref()
                .map_or(0, |handler| handler())
        }
    }

    pub fn run_time_zone_offset_handler(&self, time_ms: i64) -> i32 {
        // SAFETY: the FFI trampoline installs this handler only together with a
        // non-null opaque pointer, and QuickJS calls it only while the handler is
        // present.
        unsafe {
            (*self.time_zone_offset_handler.get())
                .as_ref()
                .map_or(0, |handler| handler(time_ms))
        }
    }

    pub fn set_can_compile_strings(&self, handler: Option<CanCompileStrings>) {
        unsafe { (*self.can_compile_strings.get()) = handler }
    }

    pub fn run_can_compile_strings<'a>(&self, ctx: Ctx<'a>, source: &str) -> bool {
        unsafe { (*self.can_compile_strings.get()).as_mut().unwrap()(ctx, source) }
    }

    #[allow(dead_code)] // not used in no_std
    pub fn set_panic(&self, panic: Box<dyn Any + Send + 'static>) {
        self.panic.set(Some(panic))
    }

    pub fn take_panic(&self) -> Option<Box<dyn Any + Send + 'static>> {
        self.panic.take()
    }

    /// Record a failed job's exception, evicting the oldest if the FIFO is full.
    ///
    /// # Safety
    /// The caller must hold the runtime lock; the queue holds live JS values.
    pub(crate) unsafe fn capture_job_error<'a>(
        &self,
        id: u64,
        ctx: &Ctx<'a>,
        value: Value<'a>,
    ) -> JobError {
        let entry = JobErrorEntry {
            id,
            value: Persistent::save(ctx, value),
        };
        let evicted = (*self.job_errors.get()).push(entry);
        // Drop after the borrow ends: a finalizer may re-enter `Opaque`.
        drop(evicted);
        JobError { id }
    }

    /// Clone a retained exception out of the runtime.
    ///
    /// # Safety
    /// The caller must hold the runtime lock; the queue holds live JS values.
    pub(crate) unsafe fn take_job_error<'a>(
        &self,
        id: u64,
        ctx: &Ctx<'a>,
    ) -> crate::Result<Value<'a>> {
        (*self.job_errors.get()).get(id, ctx)
    }

    pub fn get_class_id(&self) -> qjs::JSClassID {
        self.class_id
    }

    pub fn get_callable_id(&self) -> qjs::JSClassID {
        self.callable_class_id
    }

    /// Registers an exotic JS class for this Rust type on first use.
    ///
    /// # Safety
    /// `rt` must be the live QuickJS runtime associated with this `Opaque`.
    /// Registration must happen while holding the runtime lock. The boxed
    /// exotic methods remain allocated until after `JS_FreeRuntime` returns.
    pub(crate) unsafe fn get_or_register_exotic<C: JsClass<'js>>(
        &self,
        rt: *mut qjs::JSRuntime,
    ) -> Result<qjs::JSClassID, Error> {
        let key = VTable::get::<C>().id();
        let mut classes = self.exotic_classes.borrow_mut();
        if let Some(class) = classes.get(&key) {
            return Ok(class.id);
        }
        let methods = ExoticMethodsHolder::new(C::EXOTIC_HOOKS);
        let mut id = qjs::JS_INVALID_CLASS_ID;
        qjs::JS_NewClassID(rt, &mut id);
        let class_def = qjs::JSClassDef {
            class_name: c"RustExotic".as_ptr().cast(),
            finalizer: Some(class::ffi::exotic_class_finalizer),
            gc_mark: Some(class::ffi::exotic_class_trace),
            call: None,
            exotic: methods.as_ptr(),
        };
        if qjs::JS_NewClass(rt, id, &class_def) != 0 {
            return Err(Error::Unknown);
        }
        classes.insert(
            key,
            ExoticClass {
                id,
                _methods: methods,
            },
        );
        Ok(id)
    }

    /// Cleans up all the internal state.
    ///
    /// Called before dropping the runtime to ensure that we drop everything before freeing the
    /// runtime.
    pub fn clear(&mut self) {
        self.rejection_tracker.get_mut().take();
        self.interrupt_handler.get_mut().take();
        self.time_zone_offset_handler.get_mut().take();
        self.date_now_handler.get_mut().take();
        self.can_compile_strings.get_mut().take();
        self.deferred_property.get_mut().take();
        self.panic.take();
        let stale = self.job_errors.get_mut().take_all();
        drop(stale);
        #[cfg(feature = "futures")]
        self.spawner.take();
        self.userdata.clear();
    }
}
