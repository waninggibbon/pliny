//! Lets GPUI load fonts on iOS 26.
//!
//! CoreText describes a font with a dictionary of numbers. On iOS 26.5 a trait that is zero comes
//! back as a `CFBoolean`. GPUI 0.3.0 only accepts `CFNumber`, so it turns down every upright or
//! regular system font, its own fallbacks included, and then panics.
//!
//! GPUI's CoreText bindings are linked into this binary, so a function with the same name here is
//! the one they call. It asks CoreText and turns those booleans back into numbers.

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSMutableDictionary, NSNumber, NSObject};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFGetTypeID(object: *const c_void) -> usize;
    fn CFBooleanGetTypeID() -> usize;
}

type CopyTraits = unsafe extern "C" fn(*const c_void) -> *mut NSMutableDictionary<NSObject>;

/// Takes a `CTFontRef` and returns a dictionary that the caller owns, as CoreText's own does.
#[unsafe(no_mangle)]
extern "C" fn CTFontCopyTraits(font: *const c_void) -> *mut NSMutableDictionary<NSObject> {
    // SAFETY: the next definition of this name is CoreText's, which has this signature. It returns
    // an `NSDictionary` with string keys that we own.
    unsafe {
        let real = libc::dlsym(libc::RTLD_NEXT, c"CTFontCopyTraits".as_ptr());
        assert!(!real.is_null(), "CoreText is always linked");
        let real = std::mem::transmute::<*mut c_void, CopyTraits>(real);
        let Some(traits) = Retained::from_raw(real(font)) else {
            return std::ptr::null_mut();
        };
        let fixed: Retained<NSMutableDictionary<NSObject>> = objc2::msg_send![&traits, mutableCopy];
        for key in traits.allKeys() {
            let value: Retained<AnyObject> = objc2::msg_send![&traits, objectForKey: &*key];
            if CFGetTypeID(Retained::as_ptr(&value).cast()) == CFBooleanGetTypeID() {
                let on: bool = objc2::msg_send![&value, boolValue];
                let number = NSNumber::new_i32(on.into());
                let _: () = objc2::msg_send![&fixed, setObject: &*number, forKey: &*key];
            }
        }
        Retained::into_raw(fixed)
    }
}
