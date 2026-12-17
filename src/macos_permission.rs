//! Asks the user for the Accessibility permission.

use std::ffi::{c_uchar, c_void};

use core_foundation::{
    base::TCFType,
    boolean::CFBoolean,
    dictionary::CFDictionary,
    string::{CFString, CFStringRef},
};

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> c_uchar;
}

/// Show the system dialog and list this program in the settings, where the user
/// only has to enable it. launchd has to start the process, otherwise macOS asks
/// on behalf of the terminal or of the application that started it.
pub fn request() {
    let prompt = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options = CFDictionary::from_CFType_pairs(&[(prompt, CFBoolean::true_value())]);
    let trusted = unsafe { AXIsProcessTrustedWithOptions(options.as_CFTypeRef()) };
    log::info!("accessibility permission: {}", trusted != 0);
}
