use std::{ffi::c_void, os::unix::ffi::OsStrExt as _, path::Path, ptr};

use anyhow::bail;

type Url = *const c_void;
type Error = *const c_void;

/// `kCTFontManagerScopeProcess`
const THIS_PROCESS: u32 = 1;
/// `kCTFontManagerErrorAlreadyRegistered`
const ALREADY_REGISTERED: isize = 105;
/// `kCTFontManagerErrorDuplicatedName`, for a font that the writer installed too.
const DUPLICATED_NAME: isize = 305;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: *const c_void,
        path: *const u8,
        length: isize,
        is_folder: u8,
    ) -> Url;
    fn CFErrorGetCode(error: Error) -> isize;
    fn CFRelease(object: *const c_void);
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontManagerRegisterFontsForURL(url: Url, scope: u32, error: *mut Error) -> bool;
}

/// Lets this process use a font by the name of its family, with every weight that a variable font
/// has a name for. The file has to stay where it is. This has to come before the first text in that
/// font, because GPUI remembers what it didn't find.
///
/// GPUI's own `add_fonts` has only the usual weight of a variable font, so bold would look like the
/// rest. macOS finds the others only in a font that's registered from a file.
pub fn register_font(path: &Path) -> anyhow::Result<()> {
    let bytes = path.as_os_str().as_bytes();
    let length = isize::try_from(bytes.len())?;
    let mut error: Error = ptr::null();
    // SAFETY: the path's bytes outlive the call that reads them. The URL and the error are checked
    // before they're used, and this function owns both and releases each once.
    let code = unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(ptr::null(), bytes.as_ptr(), length, 0);
        if url.is_null() {
            bail!("{} isn't a path", path.display());
        }
        let is_registered = CTFontManagerRegisterFontsForURL(url, THIS_PROCESS, &mut error);
        CFRelease(url);
        if is_registered {
            return Ok(());
        }
        if error.is_null() {
            None
        } else {
            let code = CFErrorGetCode(error);
            CFRelease(error);
            Some(code)
        }
    };
    match code {
        Some(ALREADY_REGISTERED | DUPLICATED_NAME) => Ok(()),
        Some(code) => bail!("macOS refuses {} with error {code}", path.display()),
        None => bail!("macOS refuses {}", path.display()),
    }
}
