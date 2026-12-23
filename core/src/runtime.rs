//! QuickJS runtime related types.

mod base;
mod exotic;
pub(crate) mod job_error;
pub(crate) mod opaque;
pub(crate) mod raw;
pub(crate) mod shared_buffer;
mod userdata;

#[cfg(feature = "futures")]
mod r#async;
#[cfg(feature = "futures")]
pub(crate) mod schedular;
#[cfg(feature = "futures")]
mod spawner;
#[cfg(all(test, feature = "futures"))]
mod test;
#[cfg(feature = "futures")]
pub use spawner::DriveFuture;

use alloc::boxed::Box;
pub use base::{Runtime, WeakRuntime};
pub use job_error::JobError;
pub use userdata::{UserDataError, UserDataGuard};

#[cfg(feature = "futures")]
pub(crate) use r#async::InnerRuntime;
#[cfg(feature = "futures")]
pub use r#async::{AsyncRuntime, AsyncWeakRuntime};

use crate::value::promise::PromiseHookType;
use crate::{Atom, Ctx, Object, Result, Value};

/// The type of the promise hook.
#[cfg(not(feature = "parallel"))]
pub type PromiseHook =
    Box<dyn for<'a> Fn(Ctx<'a>, PromiseHookType, Value<'a>, Value<'a>) + 'static>;
/// The type of the promise hook.
#[cfg(feature = "parallel")]
pub type PromiseHook =
    Box<dyn for<'a> Fn(Ctx<'a>, PromiseHookType, Value<'a>, Value<'a>) + Send + 'static>;

/// The type of the promise rejection tracker.
#[cfg(not(feature = "parallel"))]
pub type RejectionTracker = Box<dyn for<'a> Fn(Ctx<'a>, Value<'a>, Value<'a>, bool) + 'static>;
/// The type of the promise rejection tracker.
#[cfg(feature = "parallel")]
pub type RejectionTracker =
    Box<dyn for<'a> Fn(Ctx<'a>, Value<'a>, Value<'a>, bool) + Send + 'static>;

/// The handler called when JavaScript evaluates a dynamic `import()`.
///
/// It receives the importing module's base name, the specifier as written, and
/// a token which must eventually be passed to
/// [`Runtime::finish_dynamic_import`].
#[cfg(not(feature = "parallel"))]
pub type DynamicImportHandler =
    Box<dyn for<'a> Fn(Ctx<'a>, &str, &str, Option<Value<'a>>, Value<'a>) + 'static>;
/// The handler called when JavaScript evaluates a dynamic `import()`.
#[cfg(feature = "parallel")]
pub type DynamicImportHandler =
    Box<dyn for<'a> Fn(Ctx<'a>, &str, &str, Option<Value<'a>>, Value<'a>) + Send + 'static>;

/// The handler that defines a property which [`Object::defer_prop`](crate::Object::defer_prop)
/// deferred, when something first uses it.
///
/// It receives the realm and the object of the property, its name, and the key it was deferred
/// with. After an error the property stays deferred and its next use calls the handler again.
#[cfg(not(feature = "parallel"))]
pub type DeferredPropertyHandler =
    Box<dyn for<'a> Fn(Ctx<'a>, Object<'a>, Atom<'a>, u32) -> Result<()> + 'static>;
/// The handler that defines a property which [`Object::defer_prop`](crate::Object::defer_prop)
/// deferred, when something first uses it.
#[cfg(feature = "parallel")]
pub type DeferredPropertyHandler =
    Box<dyn for<'a> Fn(Ctx<'a>, Object<'a>, Atom<'a>, u32) -> Result<()> + Send + 'static>;

/// The type of the interrupt handler.
#[cfg(not(feature = "parallel"))]
pub type InterruptHandler = Box<dyn FnMut() -> bool + 'static>;
/// The type of the interrupt handler.
#[cfg(feature = "parallel")]
pub type InterruptHandler = Box<dyn FnMut() -> bool + Send + 'static>;

/// The type of the local time zone offset handler. The argument is a Unix
/// timestamp in milliseconds; the return value is the offset in seconds east of
/// UTC.
/// <https://tc39.es/ecma262/#sec-local-time-zone-adjustment>
#[cfg(not(feature = "parallel"))]
pub type TimeZoneOffsetHandler = Box<dyn Fn(i64) -> i32 + 'static>;
/// The type of the local time zone offset handler. The argument is a Unix
/// timestamp in milliseconds; the return value is the offset in seconds east of
/// UTC.
/// <https://tc39.es/ecma262/#sec-local-time-zone-adjustment>
#[cfg(feature = "parallel")]
pub type TimeZoneOffsetHandler = Box<dyn Fn(i64) -> i32 + Send + 'static>;

/// The type of the current time value handler. The return value is a Unix
/// timestamp in milliseconds.
/// <https://tc39.es/ecma262/#sec-date.now>
#[cfg(not(feature = "parallel"))]
pub type DateNowHandler = Box<dyn Fn() -> i64 + 'static>;
/// The type of the current time value handler. The return value is a Unix
/// timestamp in milliseconds.
/// <https://tc39.es/ecma262/#sec-date.now>
#[cfg(feature = "parallel")]
pub type DateNowHandler = Box<dyn Fn() -> i64 + Send + 'static>;

/// The type of the string compilation handler.
#[cfg(not(feature = "parallel"))]
pub type CanCompileStrings = Box<dyn for<'a> Fn(Ctx<'a>, &str) -> bool + 'static>;
/// The type of the string compilation handler.
#[cfg(feature = "parallel")]
pub type CanCompileStrings = Box<dyn for<'a> Fn(Ctx<'a>, &str) -> bool + Send + 'static>;

/// A struct with information about the runtimes memory usage.
pub type MemoryUsage = crate::qjs::JSMemoryUsage;
