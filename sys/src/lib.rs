#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(clippy::unreadable_literal)]
#![allow(clippy::missing_safety_doc)]
#![allow(clippy::upper_case_acronyms)]
#![allow(clippy::uninlined_format_args)]
#![no_std]

use ::core::ptr;

mod realm;
pub use realm::*;

/// Common error message for converting between C `size_t` and Rust `usize`;
pub const SIZE_T_ERROR: &str =
    "conversion between C type 'size_t' and Rust type 'usize' overflowed.";

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

#[cfg(not(feature = "bindgen"))]
include!(concat!("bindings/", bindings_env!("TARGET"), ".rs"));

// https://tc39.es/ecma262/#sec-local-time-zone-adjustment
#[cfg(not(feature = "bindgen"))]
extern "C" {
    pub fn JS_SetTimeZoneOffsetHandler(
        rt: *mut JSRuntime,
        cb: Option<unsafe extern "C" fn(*mut ::core::ffi::c_void, i64) -> ::core::ffi::c_int>,
        opaque: *mut ::core::ffi::c_void,
    );
}

// https://tc39.es/ecma262/#sec-date.now
#[cfg(not(feature = "bindgen"))]
extern "C" {
    pub fn JS_SetDateNowFunc(
        rt: *mut JSRuntime,
        func: Option<unsafe extern "C" fn(*mut ::core::ffi::c_void) -> i64>,
        opaque: *mut ::core::ffi::c_void,
    );
}

#[cfg(target_pointer_width = "64")]
include!("inlines/ptr_64.rs");

#[cfg(target_pointer_width = "32")]
include!("inlines/ptr_32_nan_boxing.rs");

include!("inlines/common.rs");
include!("inlines/stack_frame.rs");
