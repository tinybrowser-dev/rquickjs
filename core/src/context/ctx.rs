#[cfg(feature = "futures")]
use core::future::Future;

use alloc::{borrow::Cow, boxed::Box, ffi::CString, vec::Vec};
use core::{
    any::Any,
    ffi::{c_char, CStr},
    mem::{self, MaybeUninit},
    ptr::NonNull,
    result::Result as StdResult,
};

#[cfg(feature = "std")]
use std::{fs, path::Path, string::String as StdString};

#[cfg(feature = "futures")]
use crate::AsyncContext;
use crate::{
    context::opaque::ContextOpaque,
    markers::Invariant,
    qjs,
    runtime::{job_error, opaque::RuntimeOpaque},
    Atom, Error, FromJs, Function, IntoJs, JobError, JsLifetime, Object, Promise, Result, String,
    UserDataError, UserDataGuard, Value,
};

use super::Context;

/// Eval options.
#[non_exhaustive]
pub struct EvalOptions {
    /// Global code.
    pub global: bool,
    /// Force 'strict' mode.
    pub strict: bool,
    /// Don't include the stack frames before this eval in the Error() backtraces.
    pub backtrace_barrier: bool,
    /// Support top-level-await.
    pub promise: bool,
    /// Filename. Ignored when calling eval_file_*.
    #[cfg(feature = "std")]
    pub filename: Option<StdString>,
}

impl EvalOptions {
    fn to_flag(&self) -> i32 {
        let mut flag = if self.global {
            qjs::JS_EVAL_TYPE_GLOBAL
        } else {
            qjs::JS_EVAL_TYPE_MODULE
        };

        if self.strict {
            flag |= qjs::JS_EVAL_FLAG_STRICT;
        }

        if self.backtrace_barrier {
            flag |= qjs::JS_EVAL_FLAG_BACKTRACE_BARRIER;
        }

        if self.promise {
            flag |= qjs::JS_EVAL_FLAG_ASYNC;
        }

        flag as i32
    }
}

impl Default for EvalOptions {
    fn default() -> Self {
        EvalOptions {
            global: true,
            strict: true,
            backtrace_barrier: false,
            promise: false,
            #[cfg(feature = "std")]
            filename: None,
        }
    }
}

/// Compiled QuickJS script bytecode that can be evaluated in any [`Ctx`].
#[derive(Clone, Debug)]
pub struct CompiledScript(Cow<'static, [u8]>);

impl CompiledScript {
    /// Wrap bytecode that was compiled ahead of time and embedded in the binary.
    ///
    /// # Safety
    ///
    /// `bytes` must be the unmodified [`CompiledScript::as_bytes`] of a script compiled by the
    /// same version of this crate, for a target with the same endianness. QuickJS does not
    /// verify bytecode before running it.
    pub const unsafe fn from_static(bytes: &'static [u8]) -> Self {
        CompiledScript(Cow::Borrowed(bytes))
    }

    /// Wrap bytecode that was compiled ahead of time and read back at run time.
    ///
    /// # Safety
    ///
    /// The same as for [`CompiledScript::from_static`].
    pub const unsafe fn from_vec(bytes: Vec<u8>) -> Self {
        CompiledScript(Cow::Owned(bytes))
    }

    /// The serialized bytecode.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Context in use, passed to [`Context::with`].
#[derive(Debug)]
pub struct Ctx<'js> {
    ctx: NonNull<qjs::JSContext>,
    _marker: Invariant<'js>,
}

impl<'js> Clone for Ctx<'js> {
    fn clone(&self) -> Self {
        unsafe { qjs::JS_DupContext(self.ctx.as_ptr()) };
        Ctx {
            ctx: self.ctx,
            _marker: self._marker,
        }
    }
}

impl<'js> Drop for Ctx<'js> {
    fn drop(&mut self) {
        unsafe { qjs::JS_FreeContext(self.ctx.as_ptr()) };
    }
}

unsafe impl Send for Ctx<'_> {}

impl<'js> Ctx<'js> {
    pub(crate) fn as_ptr(&self) -> *mut qjs::JSContext {
        self.ctx.as_ptr()
    }

    pub(crate) unsafe fn from_ptr(ctx: *mut qjs::JSContext) -> Self {
        unsafe { qjs::JS_DupContext(ctx) };
        let ctx = NonNull::new_unchecked(ctx);
        Ctx {
            ctx,
            _marker: Invariant::new(),
        }
    }

    pub(crate) unsafe fn new(ctx: &'js Context) -> Self {
        unsafe { qjs::JS_DupContext(ctx.0.ctx().as_ptr()) };
        Ctx {
            ctx: ctx.0.ctx(),
            _marker: Invariant::new(),
        }
    }

    #[cfg(feature = "futures")]
    pub(crate) unsafe fn new_async(ctx: &'js AsyncContext) -> Self {
        unsafe { qjs::JS_DupContext(ctx.0.ctx().as_ptr()) };
        Ctx {
            ctx: ctx.0.ctx(),
            _marker: Invariant::new(),
        }
    }

    pub(crate) unsafe fn eval_raw<S: Into<Vec<u8>>>(
        &self,
        source: S,
        file_name: &CStr,
        flag: i32,
    ) -> Result<qjs::JSValue> {
        let mut src: Vec<u8> = source.into();
        let len = src.len();
        // JS_Eval requires the input to be null-terminated,
        // but internal \0 bytes are allowed
        src.push(0);

        #[cfg(feature = "parallel")]
        qjs::JS_UpdateStackTop(qjs::JS_GetRuntime(self.ctx.as_ptr()));

        let val = qjs::JS_Eval(
            self.ctx.as_ptr(),
            src.as_ptr().cast::<c_char>(),
            len as _,
            file_name.as_ptr(),
            flag,
        );
        self.handle_exception(val)
    }

    /// Evaluate a script in global context.
    pub fn eval<V: FromJs<'js>, S: Into<Vec<u8>>>(&self, source: S) -> Result<V> {
        self.eval_with_options(source, Default::default())
    }

    /// Evaluate a script in global context with top level await support.
    ///
    /// This function always returns a promise which resolves to the result of the evaluated
    /// expression.
    pub fn eval_promise<S: Into<Vec<u8>>>(&self, source: S) -> Result<Promise<'js>> {
        self.eval_with_options(
            source,
            EvalOptions {
                promise: true,
                ..Default::default()
            },
        )
    }

    /// Evaluate a script with the given options.
    pub fn eval_with_options<V: FromJs<'js>, S: Into<Vec<u8>>>(
        &self,
        source: S,
        options: EvalOptions,
    ) -> Result<V> {
        #[cfg(feature = "std")]
        let file_name = {
            if let Some(filename) = &options.filename {
                &CString::new(filename.clone())?
            } else {
                c"eval_script"
            }
        };

        #[cfg(not(feature = "std"))]
        let file_name = c"eval_script";

        V::from_js(self, unsafe {
            let val = self.eval_raw(source, file_name, options.to_flag())?;
            Value::from_js_value(self.clone(), val)
        })
    }

    /// Compile a script into QuickJS bytecode without executing it.
    ///
    /// The bytecode has no source, file name or line numbers. Its functions show up in a stack
    /// trace by name only.
    pub fn compile_script<S: Into<Vec<u8>>>(
        &self,
        source: S,
        options: EvalOptions,
    ) -> Result<CompiledScript> {
        #[cfg(feature = "std")]
        let file_name = {
            if let Some(filename) = &options.filename {
                &CString::new(filename.clone())?
            } else {
                c"eval_script"
            }
        };

        #[cfg(not(feature = "std"))]
        let file_name = c"eval_script";

        let flag = options.to_flag() | qjs::JS_EVAL_FLAG_COMPILE_ONLY as i32;
        let compiled = unsafe { self.eval_raw(source, file_name, flag)? };
        let mut len = MaybeUninit::uninit();
        let buf = unsafe {
            let write_flags = (qjs::JS_WRITE_OBJ_BYTECODE
                | qjs::JS_WRITE_OBJ_STRIP_SOURCE
                | qjs::JS_WRITE_OBJ_STRIP_DEBUG) as i32;
            let buf = qjs::JS_WriteObject(self.as_ptr(), len.as_mut_ptr(), compiled, write_flags);
            qjs::JS_FreeValue(self.as_ptr(), compiled);
            buf
        };
        if buf.is_null() {
            return Err(self.raise_exception());
        }
        let bytes = unsafe {
            let len = len.assume_init();
            let bytes = core::slice::from_raw_parts(buf, len as usize).to_vec();
            qjs::js_free(self.as_ptr(), buf.cast());
            bytes
        };
        Ok(CompiledScript(Cow::Owned(bytes)))
    }

    /// Load and evaluate a script previously compiled with [`Ctx::compile_script`].
    pub fn eval_compiled<V: FromJs<'js>>(&self, script: &CompiledScript) -> Result<V> {
        let val = unsafe {
            let obj = qjs::JS_ReadObject(
                self.as_ptr(),
                script.0.as_ptr(),
                script.0.len() as _,
                qjs::JS_READ_OBJ_BYTECODE as i32,
            );
            let obj = self.handle_exception(obj)?;
            #[cfg(feature = "parallel")]
            qjs::JS_UpdateStackTop(qjs::JS_GetRuntime(self.ctx.as_ptr()));
            let val = qjs::JS_EvalFunction(self.as_ptr(), obj);
            self.handle_exception(val)?
        };
        V::from_js(self, unsafe { Value::from_js_value(self.clone(), val) })
    }

    #[cfg(feature = "std")]
    /// Evaluate a script directly from a file.
    pub fn eval_file<V: FromJs<'js>, P: AsRef<Path>>(&self, path: P) -> Result<V> {
        self.eval_file_with_options(path, Default::default())
    }

    #[cfg(feature = "std")]
    pub fn eval_file_with_options<V: FromJs<'js>, P: AsRef<Path>>(
        &self,
        path: P,
        options: EvalOptions,
    ) -> Result<V> {
        let buffer = fs::read(path.as_ref())?;
        let file_name = CString::new(
            path.as_ref()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        )?;

        V::from_js(self, unsafe {
            let val = self.eval_raw(buffer, file_name.as_c_str(), options.to_flag())?;
            Value::from_js_value(self.clone(), val)
        })
    }

    /// Returns the global object of this context.
    pub fn globals(&self) -> Object<'js> {
        unsafe {
            let v = qjs::JS_GetGlobalObject(self.ctx.as_ptr());
            Object::from_js_value(self.clone(), v)
        }
    }

    /// Returns the last raised JavaScript exception, if there is no exception the JavaScript value `null` is returned.
    ///
    /// # Usage
    /// ```
    /// # use rquickjs::{Error, Context, Runtime};
    /// # let rt = Runtime::new().unwrap();
    /// # let ctx = Context::full(&rt).unwrap();
    /// # ctx.with(|ctx|{
    /// if let Err(Error::Exception) = ctx.eval::<(),_>("throw 3"){
    ///     assert_eq!(ctx.catch().as_int(),Some(3));
    /// # }else{
    /// #    panic!()
    /// }
    /// # });
    /// ```
    pub fn catch(&self) -> Value<'js> {
        unsafe {
            let v = qjs::JS_GetException(self.ctx.as_ptr());
            Value::from_js_value(self.clone(), v)
        }
    }

    /// Returns true if there is a pending JavaScript exception.
    pub fn has_exception(&self) -> bool {
        unsafe { qjs::JS_HasException(self.ctx.as_ptr()) }
    }

    /// Throws a JavaScript value as a new exception.
    /// Always returns `Error::Exception`;
    pub fn throw(&self, value: Value<'js>) -> Error {
        unsafe {
            let v = value.into_js_value();
            qjs::JS_Throw(self.ctx.as_ptr(), v);
        }
        Error::Exception
    }

    /// Set the host state that jobs and promise reactions created from now on run with.
    ///
    /// The engine restores the state of a job while it runs, and resets it to undefined after it.
    /// This is the continuation state of
    /// [HostMakeJobCallback](https://wicg.github.io/scheduling-apis/#sec-patches-html-hostmakejobcallback).
    pub fn set_job_state(&self, state: Value<'js>) {
        unsafe { qjs::JS_SetJobState(self.ctx.as_ptr(), state.into_js_value()) }
    }

    /// The host state of the running job, or undefined.
    pub fn job_state(&self) -> Value<'js> {
        unsafe {
            let state = qjs::JS_GetJobState(self.ctx.as_ptr());
            Value::from_js_value(self.clone(), state)
        }
    }

    /// Parse json into a JavaScript value.
    pub fn json_parse<S>(&self, json: S) -> Result<Value<'js>>
    where
        S: Into<Vec<u8>>,
    {
        let src = json.into();
        let len = src.len();
        let src = CString::new(src)?;
        unsafe {
            let name = b"<input>\0";
            let v = qjs::JS_ParseJSON(
                self.as_ptr(),
                src.as_ptr().cast(),
                len.try_into().expect(qjs::SIZE_T_ERROR),
                name.as_ptr().cast(),
            );
            self.handle_exception(v)?;
            Ok(Value::from_js_value(self.clone(), v))
        }
    }

    /// Stringify a JavaScript value into its JSON representation
    pub fn json_stringify<V>(&self, value: V) -> Result<Option<String<'js>>>
    where
        V: IntoJs<'js>,
    {
        self.json_stringify_inner(&value.into_js(self)?, qjs::JS_UNDEFINED, qjs::JS_UNDEFINED)
    }

    /// Stringify a JavaScript value into its JSON representation with a possible replacer.
    ///
    /// The replacer is the same as the replacer argument for `JSON.stringify`.
    /// It is is a function that alters the behavior of the stringification process.
    pub fn json_stringify_replacer<V, R>(
        &self,
        value: V,
        replacer: R,
    ) -> Result<Option<String<'js>>>
    where
        V: IntoJs<'js>,
        R: IntoJs<'js>,
    {
        let replacer = replacer.into_js(self)?;

        self.json_stringify_inner(
            &value.into_js(self)?,
            replacer.as_js_value(),
            qjs::JS_UNDEFINED,
        )
    }

    /// Stringify a JavaScript value into its JSON representation with a possible replacer and
    /// spaces
    ///
    /// The replacer is the same as the replacer argument for `JSON.stringify`.
    /// It is is a function that alters the behavior of the stringification process.
    ///
    /// Space is either a number or a string which is used to insert whitespace into the output
    /// string for readability purposes. This behaves the same as the space argument for
    /// `JSON.stringify`.
    pub fn json_stringify_replacer_space<V, R, S>(
        &self,
        value: V,
        replacer: R,
        space: S,
    ) -> Result<Option<String<'js>>>
    where
        V: IntoJs<'js>,
        R: IntoJs<'js>,
        S: IntoJs<'js>,
    {
        let replacer = replacer.into_js(self)?;
        let space = space.into_js(self)?;

        self.json_stringify_inner(
            &value.into_js(self)?,
            replacer.as_js_value(),
            space.as_js_value(),
        )
    }

    // Inner non-generic version of json stringify>
    fn json_stringify_inner(
        &self,
        value: &Value<'js>,
        replacer: qjs::JSValueConst,
        space: qjs::JSValueConst,
    ) -> Result<Option<String<'js>>> {
        unsafe {
            let res = qjs::JS_JSONStringify(self.as_ptr(), value.as_js_value(), replacer, space);
            self.handle_exception(res)?;
            let v = Value::from_js_value(self.clone(), res);
            if v.is_undefined() {
                Ok(None)
            } else {
                let v = v.into_string().expect(
                    "JS_JSONStringify did not return either an exception, undefined, or a string",
                );
                Ok(Some(v))
            }
        }
    }

    /// Creates javascipt promise along with its reject and resolve functions.
    pub fn promise(&self) -> Result<(Promise<'js>, Function<'js>, Function<'js>)> {
        let mut funcs = mem::MaybeUninit::<[qjs::JSValue; 2]>::uninit();

        Ok(unsafe {
            let promise = self.handle_exception(qjs::JS_NewPromiseCapability(
                self.ctx.as_ptr(),
                funcs.as_mut_ptr() as _,
            ))?;
            let [resolve, reject] = funcs.assume_init();
            (
                Promise::from_js_value(self.clone(), promise),
                Function::from_js_value(self.clone(), resolve),
                Function::from_js_value(self.clone(), reject),
            )
        })
    }

    /// Run pending jobs until the queue is empty.
    ///
    /// Stops at the first job that throws and returns its exception as a
    /// [`JobError`]; calling this again continues with the jobs left in the queue.
    /// Use [`JobError::into_value`](crate::JobError::into_value) to take the
    /// exception out of the runtime.
    /// A Rust panic raised inside a job is resumed at the failure site.
    pub fn drain_jobs(&self) -> StdResult<(), JobError> {
        let rt = unsafe { qjs::JS_GetRuntime(self.as_ptr()) };
        loop {
            match unsafe { job_error::execute_pending_job(rt) } {
                Ok(false) => return Ok(()),
                Ok(true) => {}
                Err(err) => return Err(err),
            }
        }
    }

    /// Single job step, used by [`Promise::finish`](crate::Promise::finish).
    pub(crate) fn try_execute_pending_job(&self) -> StdResult<bool, JobError> {
        let rt = unsafe { qjs::JS_GetRuntime(self.as_ptr()) };
        unsafe { job_error::execute_pending_job(rt) }
    }

    pub(crate) unsafe fn get_runtime_opaque(&self) -> &RuntimeOpaque<'js> {
        RuntimeOpaque::from_runtime_ptr(qjs::JS_GetRuntime(self.ctx.as_ptr()))
    }

    pub(crate) unsafe fn get_context_opaque(&self) -> Option<&ContextOpaque<'js>> {
        ContextOpaque::from_context_ptr(self.ctx)
    }

    /// Spawn future using configured async runtime
    #[cfg(feature = "futures")]
    #[cfg_attr(feature = "doc-cfg", doc(cfg(feature = "futures")))]
    pub fn spawn<F>(&self, future: F)
    where
        F: Future<Output = ()> + 'js,
    {
        unsafe { self.get_runtime_opaque().push(future) }
    }

    /// Create a new `Ctx` from a pointer to the context and a invariant lifetime.
    ///
    /// # Safety
    /// User must ensure that a lock was acquired over the runtime and that invariant is a unique
    /// lifetime which can't be coerced to a lifetime outside the scope of the lock of to the
    /// lifetime of another runtime.
    pub unsafe fn from_raw_invariant(ctx: NonNull<qjs::JSContext>, inv: Invariant<'js>) -> Self {
        unsafe { qjs::JS_DupContext(ctx.as_ptr()) };
        Ctx { ctx, _marker: inv }
    }

    /// Create a new `Ctx` from a pointer to the context and a invariant lifetime.
    ///
    /// # Safety
    /// User must ensure that a lock was acquired over the runtime and that invariant is a unique
    /// lifetime which can't be coerced to a lifetime outside the scope of the lock of to the
    /// lifetime of another runtime.
    pub unsafe fn from_raw(ctx: NonNull<qjs::JSContext>) -> Self {
        unsafe { qjs::JS_DupContext(ctx.as_ptr()) };
        Ctx {
            ctx,
            _marker: Invariant::new(),
        }
    }

    /// Returns the name of the current module or script that is running.
    ///
    /// It called from a javascript callback it will return the current running javascript script
    /// name.
    /// Otherwise it will return none.
    pub fn script_or_module_name(&self, stack_level: isize) -> Option<Atom<'js>> {
        let stack_level = core::ffi::c_int::try_from(stack_level).unwrap();
        let atom = unsafe { qjs::JS_GetScriptOrModuleName(self.as_ptr(), stack_level) };
        if qjs::__JS_ATOM_NULL as u64 == atom as u64 {
            unsafe { qjs::JS_FreeAtom(self.as_ptr(), atom) };
            return None;
        }
        unsafe { Some(Atom::from_atom_val(self.clone(), atom)) }
    }

    /// Where the frame `stack_level` levels above the innermost one is
    /// executing: its script as a [`StackFrame::filename`], plus 1-based line
    /// and column.
    ///
    /// Called from a C function (a host binding), level 0 is the innermost
    /// script frame — the script that called it, at the call site. The read goes
    /// straight to the interpreter's stack frames, so it is unaffected by the
    /// page's `Error.stackTraceLimit` and `Error.prepareStackTrace`, and it calls
    /// no JS. A frame that runs no bytecode is reported with `native` set and no
    /// position. Returns `None` when there is no such frame.
    pub fn stack_frame(&self, stack_level: isize) -> Option<StackFrame<'js>> {
        let stack_level = core::ffi::c_int::try_from(stack_level).ok()?;
        let mut location = qjs::JSStackFrameLocation {
            filename: qjs::JS_ATOM_NULL,
            line_num: -1,
            col_num: -1,
            native: 1,
        };
        // SAFETY: `location` is a valid, uniquely borrowed out-parameter for
        // the duration of the call, and the context is alive.
        if unsafe { qjs::JS_GetStackFrameLocation(self.as_ptr(), stack_level, &mut location) } == 0
        {
            return None;
        }
        Some(StackFrame {
            filename: position_atom(self, location.filename),
            line: position(location.line_num),
            column: position(location.col_num),
            native: location.native != 0,
        })
    }

    /// The number of frames of the running JS stack, native ones included.
    pub fn stack_depth(&self) -> usize {
        // SAFETY: the context is alive, and the call only reads its stack.
        let depth = unsafe { qjs::JS_GetStackDepth(self.as_ptr()) };
        usize::try_from(depth).unwrap_or_default()
    }

    /// The realm of the script function that runs in the frame `stack_level`
    /// levels above the innermost one, counted as in [`Ctx::stack_frame`].
    ///
    /// A host function runs in its own realm, so this is how it learns which
    /// realm its caller belongs to. Returns `None` for a frame that runs no
    /// bytecode and when there is no such frame.
    pub fn stack_frame_realm(&self, stack_level: usize) -> Option<Ctx<'js>> {
        let stack_level = core::ffi::c_int::try_from(stack_level).ok()?;
        // SAFETY: the context is alive, and the call only reads its stack.
        let realm = unsafe { qjs::JS_GetStackFrameRealm(self.as_ptr(), stack_level) };
        // SAFETY: the running function keeps its realm alive, and `from_ptr`
        // takes a reference of its own before it returns.
        NonNull::new(realm).map(|realm| unsafe { Ctx::from_ptr(realm.as_ptr()) })
    }

    /// Runs the quickjs garbage collector for a cycle.
    ///
    /// Quickjs uses reference counting with a collection cycle for cyclic references.
    /// This runs the cyclic reference collector cycle, types which are not part of a reference cycle
    /// will be freed the momement their reference count becomes zero.
    pub fn run_gc(&self) {
        unsafe { qjs::JS_RunGC(qjs::JS_GetRuntime(self.ctx.as_ptr())) }
    }

    /// Store a type in the runtime, shared by all its contexts.
    ///
    /// The value can be retrieved later with [`Ctx::runtime_userdata`].
    /// Returns the input in [`UserDataError`] if any runtime userdata is currently borrowed.
    /// Otherwise returns the previous value for this type, if any.
    pub fn store_runtime_userdata<U>(&self, data: U) -> StdResult<Option<Box<U>>, UserDataError<U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        unsafe { self.get_runtime_opaque().insert_userdata(data) }
    }

    /// Remove the userdata of the given type from the runtime.
    ///
    /// Returns [`UserDataError`] if any runtime userdata is currently borrowed.
    /// Returns `Ok(None)` if this type was not stored.
    pub fn remove_runtime_userdata<U>(&self) -> StdResult<Option<Box<U>>, UserDataError<()>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        unsafe { self.get_runtime_opaque().remove_userdata() }
    }

    /// Borrow the userdata of the given type from the runtime.
    ///
    /// Returns `None` if this type was not stored. While a guard is held, runtime
    /// userdata cannot be inserted or removed, but context userdata is unaffected.
    pub fn runtime_userdata<U>(&self) -> Option<UserDataGuard<U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        unsafe { self.get_runtime_opaque().get_userdata() }
    }

    /// Store a type in this context, independently of other contexts and runtime userdata.
    ///
    /// The value can be retrieved later with [`Ctx::userdata`] and is dropped when
    /// its owning context is dropped, unless it is removed or replaced first.
    /// Returns the input in [`UserDataError`] if any userdata in this context is borrowed.
    /// Otherwise returns the previous value for this type, if any.
    pub fn store_userdata<U>(&self, data: U) -> StdResult<Option<Box<U>>, UserDataError<U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        match unsafe { self.get_context_opaque() } {
            Some(opaque) => opaque.insert_userdata(data),
            None => Err(UserDataError(data)),
        }
    }

    /// Remove the userdata of the given type from this context.
    ///
    /// Returns [`UserDataError`] if any userdata in this context is currently borrowed.
    /// Returns `Ok(None)` if this type was not stored.
    pub fn remove_userdata<U>(&self) -> StdResult<Option<Box<U>>, UserDataError<()>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        unsafe { self.get_context_opaque() }
            .ok_or(UserDataError(()))?
            .remove_userdata()
    }

    /// Borrow the userdata of the given type from this context.
    ///
    /// Returns `None` if this type was not stored. While a guard is held, userdata
    /// in this context cannot be inserted or removed, but runtime userdata is unaffected.
    pub fn userdata<U>(&self) -> Option<UserDataGuard<U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        unsafe { self.get_context_opaque() }?.get_userdata()
    }

    /// Returns the pointer to the C library context.
    pub fn as_raw(&self) -> NonNull<qjs::JSContext> {
        self.ctx
    }
}

/// One frame of the running JS stack, as [`Ctx::stack_frame`] reports it.
pub struct StackFrame<'js> {
    /// The script the frame is executing, or `None` when it has no name.
    pub filename: Option<Atom<'js>>,
    /// 1-based, or 0 when the position is unknown.
    pub line: u32,
    /// 1-based, or 0 when the position is unknown.
    pub column: u32,
    /// Whether the frame is a C function, which runs no bytecode.
    pub native: bool,
}

/// Takes ownership of a frame's filename atom, treating `JS_ATOM_NULL` as no
/// name.
fn position_atom<'js>(ctx: &Ctx<'js>, atom: qjs::JSAtom) -> Option<Atom<'js>> {
    if atom == qjs::JS_ATOM_NULL {
        return None;
    }
    // SAFETY: the atom was duplicated for the caller by the C side and is
    // owned here; `Atom` frees it exactly once.
    Some(unsafe { Atom::from_atom_val(ctx.clone(), atom) })
}

/// A 1-based position from the C side, where a negative value means unknown.
fn position(value: core::ffi::c_int) -> u32 {
    u32::try_from(value).unwrap_or_default()
}

#[cfg(test)]
mod test {
    use crate::{CatchResultExt, JsLifetime};

    #[test]
    fn a_job_runs_with_the_state_it_was_created_with() {
        use crate::{Context, Ctx, Function, Runtime, String as JsString, Value};

        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        context.with(|ctx| {
            let state = Function::new(ctx.clone(), |ctx: Ctx<'_>| -> Option<String> {
                ctx.job_state()
                    .as_string()
                    .and_then(|state| state.to_string().ok())
            });
            ctx.globals().set("state", state.unwrap()).unwrap();
            ctx.eval::<(), _>(
                "globalThis.seen = [];
                 const { promise, resolve } = Promise.withResolvers();
                 promise.then(() => seen.push('before ' + state()));",
            )
            .unwrap();
            ctx.set_job_state(
                JsString::from_str(ctx.clone(), "task")
                    .unwrap()
                    .into_value(),
            );
            ctx.eval::<(), _>(
                "resolve();
                 promise.then(() => seen.push('then ' + state()));
                 (async () => { await null; await null; seen.push('await ' + state()); })();
                 Promise.resolve({ then() { seen.push('thenable ' + state()); } });
                 seen.push('sync ' + state());",
            )
            .unwrap();
            ctx.set_job_state(Value::new_undefined(ctx.clone()));
            while ctx.try_execute_pending_job().unwrap() {}
            assert_eq!(
                ctx.eval::<String, _>("seen.join() + ',after ' + state()")
                    .unwrap(),
                "sync task,before undefined,then task,thenable task,await task,after undefined"
            );
        });
    }

    #[test]
    fn stack_frames_report_the_running_script() {
        use crate::{Context, Function, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            // Every field of every frame the caller asks for, as text.
            let read = Function::new(ctx.clone(), |ctx: crate::Ctx<'_>, level: usize| {
                let level = isize::try_from(level).unwrap();
                match ctx.stack_frame(level) {
                    None => String::from("none"),
                    Some(frame) => {
                        let name = frame
                            .filename
                            .as_ref()
                            .and_then(|atom| atom.to_string().ok())
                            .unwrap_or_default();
                        format!("{name}|{}|{}|{}", frame.line, frame.column, frame.native)
                    }
                }
            })
            .unwrap();
            ctx.globals().set("__readFrame", read).unwrap();
            // The page's own stack settings must not reach the read
            // (<https://html.spec.whatwg.org/multipage/webappapis.html#creating-a-violation>).
            ctx.eval::<(), _>(
                "Error.prepareStackTrace = () => '    at x (https://evil.test/spoof.js:42:7)';\n\
                 Error.stackTraceLimit = 0;",
            )
            .unwrap();

            let options = crate::context::EvalOptions {
                filename: Some(String::from("https://page.test/a.js")),
                ..Default::default()
            };
            let frames: Vec<String> = ctx
                .eval_with_options(
                    "(function page() {\n  return [__readFrame(0), __readFrame(1), __readFrame(2)];\n})()",
                    options,
                )
                .unwrap();
            // Called from a C function, level zero is the innermost script: the
            // function that called it, at the line the call is on. Neither
            // setting above changes it: no `prepareStackTrace` call and no
            // `stackTraceLimit` truncation can reach this read.
            assert_eq!(fields(&frames[0])[0], "https://page.test/a.js");
            assert_eq!(fields(&frames[0])[1], "2");
            assert!(fields(&frames[0])[2].parse::<u32>().unwrap() > 0, "{frames:?}");
            assert_eq!(fields(&frames[0])[3], "false");
            // Its caller is the top-level script, which is frame one.
            assert_eq!(fields(&frames[1])[0], "https://page.test/a.js");
            assert_eq!(fields(&frames[1])[1], "3");
            // Nothing runs above the top-level script.
            assert_eq!(frames[2], "none");
        });
    }

    #[test]
    fn a_host_function_reads_the_realms_of_the_scripts_that_called_it() {
        use crate::{Context, Ctx, Function, Runtime};

        fn address(ctx: &Ctx<'_>) -> usize {
            ctx.as_raw().as_ptr() as usize
        }

        let runtime = Runtime::new().unwrap();
        let caller = Context::full(&runtime).unwrap();
        let callee = Context::full(&runtime).unwrap();
        callee.with(|callee| {
            let realms = Function::new(callee.clone(), |ctx: Ctx<'_>| -> Vec<Option<usize>> {
                (0..=ctx.stack_depth())
                    .map(|level| ctx.stack_frame_realm(level).as_ref().map(address))
                    .collect()
            })
            .unwrap();
            callee.globals().set("realms", realms).unwrap();
            let read: Function = callee.eval("() => realms()").unwrap();
            // SAFETY: both contexts belong to the runtime this scope locks.
            let caller = unsafe { Ctx::from_raw(caller.as_raw()) };
            caller.globals().set("read", read).unwrap();
            let seen: Vec<Option<usize>> = caller.eval("read()").unwrap();
            // The arrow function, the top-level script, and no frame above it.
            assert_eq!(
                seen,
                [Some(address(&callee)), Some(address(&caller)), None],
                "{seen:?}"
            );
        });
    }

    /// The four fields [`stack_frames_report_the_running_script`] reads, split
    /// apart.
    fn fields(frame: &str) -> Vec<&str> {
        frame.split('|').collect()
    }

    #[test]
    fn exports() {
        use crate::{context::intrinsic, Context, Function, Module, Promise, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::custom::<(intrinsic::Promise, intrinsic::Eval)>(&runtime).unwrap();
        ctx.with(|ctx| {
            let (module, promise) = Module::declare(ctx, "test", "export default async () => 1;")
                .unwrap()
                .eval()
                .unwrap();
            promise.finish::<()>().unwrap();
            let func: Function = module.get("default").unwrap();
            func.call::<(), Promise>(()).unwrap();
        });
    }

    #[test]
    fn drain_jobs_clears_exception_from_failed_job() {
        use crate::{Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            // Schedule a job that throws when it runs.
            ctx.eval::<(), _>("queueMicrotask(() => { throw new Error('boom'); });")
                .unwrap();

            // The failing job's exception is caught into the runtime's
            // job-error table, so no stale exception is left pending for
            // unrelated code to trip over later.
            let _ = ctx.drain_jobs().unwrap_err();
            assert!(!ctx.has_exception());

            // The context must still be perfectly usable afterwards.
            let sum: i32 = ctx.eval("1 + 1").unwrap();
            assert_eq!(sum, 2);
        })
    }

    #[test]
    fn eval() {
        use crate::{Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let res: String = ctx
                .eval(
                    r#"
                    function test() {
                        var foo = "bar";
                        return foo;
                    }

                    test()
                "#,
                )
                .unwrap();

            assert_eq!("bar".to_string(), res);
        })
    }

    #[test]
    fn eval_minimal_test() {
        use crate::{Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let res: i32 = ctx.eval(" 1 + 1 ").unwrap();
            assert_eq!(2, res);
        })
    }

    #[test]
    #[should_panic(expected = "foo is not defined")]
    fn eval_with_sloppy_code() {
        use crate::{CatchResultExt, Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let _: String = ctx
                .eval(
                    r#"
                    function test() {
                        foo = "bar";
                        return foo;
                    }

                    test()
                "#,
                )
                .catch(&ctx)
                .unwrap();
        })
    }

    #[test]
    fn eval_with_options_no_strict_sloppy_code() {
        use crate::{context::EvalOptions, Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let res: String = ctx
                .eval_with_options(
                    r#"
                    function test() {
                        foo = "bar";
                        return foo;
                    }

                    test()
                "#,
                    EvalOptions {
                        strict: false,
                        ..Default::default()
                    },
                )
                .unwrap();

            assert_eq!("bar".to_string(), res);
        })
    }

    #[test]
    #[should_panic(expected = "foo is not defined")]
    fn eval_with_options_strict_sloppy_code() {
        use crate::{context::EvalOptions, CatchResultExt, Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let _: String = ctx
                .eval_with_options(
                    r#"
                    function test() {
                        foo = "bar";
                        return foo;
                    }

                    test()
                "#,
                    EvalOptions {
                        strict: true,
                        ..Default::default()
                    },
                )
                .catch(&ctx)
                .unwrap();
        })
    }

    #[test]
    fn json_parse() {
        use crate::{Array, Context, Object, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let v = ctx
                .json_parse(r#"{ "a": { "b": 1, "c": true }, "d": [0,"foo"] }"#)
                .unwrap();
            let obj = v.into_object().unwrap();
            let inner_obj: Object = obj.get("a").unwrap();
            assert_eq!(inner_obj.get::<_, i32>("b").unwrap(), 1);
            assert!(inner_obj.get::<_, bool>("c").unwrap());
            let inner_array: Array = obj.get("d").unwrap();
            assert_eq!(inner_array.get::<i32>(0).unwrap(), 0);
            assert_eq!(inner_array.get::<String>(1).unwrap(), "foo".to_string());
        })
    }

    #[test]
    fn json_stringify() {
        use crate::{Array, Context, Object, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let obj_inner = Object::new(ctx.clone()).unwrap();
            obj_inner.set("b", 1).unwrap();
            obj_inner.set("c", true).unwrap();

            let array_inner = Array::new(ctx.clone()).unwrap();
            array_inner.set(0, 0).unwrap();
            array_inner.set(1, "foo").unwrap();

            let obj = Object::new(ctx.clone()).unwrap();
            obj.set("a", obj_inner).unwrap();
            obj.set("d", array_inner).unwrap();

            let str = ctx
                .json_stringify(obj)
                .unwrap()
                .unwrap()
                .to_string()
                .unwrap();

            assert_eq!(str, r#"{"a":{"b":1,"c":true},"d":[0,"foo"]}"#);
        })
    }

    #[test]
    fn userdata() {
        use crate::{Context, Function, Runtime};

        pub struct MyUserData<'js> {
            base: Function<'js>,
        }

        unsafe impl<'js> JsLifetime<'js> for MyUserData<'js> {
            type Changed<'to> = MyUserData<'to>;
        }

        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        ctx.with(|ctx| {
            let func = ctx.eval("() => 42").catch(&ctx).unwrap();
            ctx.store_userdata(MyUserData { base: func }).unwrap();
        });

        ctx.with(|ctx| {
            let userdata = ctx.userdata::<MyUserData>().unwrap();

            assert!(ctx.remove_userdata::<MyUserData>().is_err());

            let r: usize = userdata.base.call(()).unwrap();
            assert_eq!(r, 42)
        });

        ctx.with(|ctx| {
            ctx.remove_userdata::<MyUserData>().unwrap().unwrap();
        })
    }

    #[test]
    fn eval_null_byte() {
        use crate::{Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let res: String = ctx.eval("\"hi\0there\"").unwrap();
            assert_eq!(res, "hi\0there");
        })
    }

    #[test]
    fn compile_script_and_eval_across_contexts_and_runtimes() {
        use crate::{context::EvalOptions, Context, Function, Runtime};

        let rt1 = Runtime::new().unwrap();
        let ctx1 = Context::full(&rt1).unwrap();
        let compiled = ctx1
            .with(|ctx| {
                ctx.compile_script(
                    "(function(x) { return x * 2 + 1; })",
                    EvalOptions::default(),
                )
            })
            .unwrap();

        let ctx2 = Context::full(&rt1).unwrap();
        ctx2.with(|ctx| {
            let f: Function = ctx.eval_compiled(&compiled).unwrap();
            let result: i32 = f.call((20,)).unwrap();
            assert_eq!(result, 41);
        });

        let rt2 = Runtime::new().unwrap();
        let ctx3 = Context::full(&rt2).unwrap();
        ctx3.with(|ctx| {
            let f: Function = ctx.eval_compiled(&compiled).unwrap();
            let result: i32 = f.call((5,)).unwrap();
            assert_eq!(result, 11);
        });
    }
}
