//! Local macOS verification for the running Benilla image. No game data, other
//! process, network connection or realm attestation is involved.
use benilla_app::{TbcIntegrityFailed, TbcVerifiedImage};
use std::ffi::{c_char, c_void, CString, OsStr};
use std::ptr;

const PIN: &str = "BENILLA_TBC_EXPECTED_CDHASH";
type Ref = *const c_void;
type Status = i32;

// Security.framework CSCommon.h and SecStaticCode.h. This preflight is local,
// not an online notarization or certificate revocation check.
const NO_NETWORK: u32 = 1 << 29;
const STRICT: u32 = 1 << 4;

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecCodeInfoUnique: Ref;
    fn SecCodeCopySigningInformation(code: Ref, flags: u32, info: *mut Ref) -> Status;
    fn SecCodeCopySelf(flags: u32, code: *mut Ref) -> Status;
    fn SecCodeCopyStaticCode(code: Ref, flags: u32, disk: *mut Ref) -> Status;
    fn SecRequirementCreateWithString(text: Ref, flags: u32, req: *mut Ref) -> Status;
    fn SecCodeCheckValidity(code: Ref, flags: u32, req: Ref) -> Status;
    fn SecStaticCodeCheckValidity(disk: Ref, flags: u32, req: Ref) -> Status;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
    fn CFGetTypeID(object: Ref) -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(data: Ref) -> isize;
    fn CFDataGetBytePtr(data: Ref) -> *const u8;
    fn CFRelease(object: Ref);
}

// Only non-null, retained Create/Copy results enter this wrapper.
struct Owned(Ref);

impl Owned {
    fn new(object: Ref) -> Result<Self, String> {
        if object.is_null() {
            return Err("macOS returned no signing object".into());
        }
        Ok(Self(object))
    }

    fn copy(stage: &str, f: impl FnOnce(*mut Ref) -> Status) -> Result<Self, String> {
        let mut object = ptr::null();
        check(stage, f(&mut object))?;
        Self::new(object)
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: each object holds one retained reference and is never cloned.
        unsafe { CFRelease(self.0) }
    }
}

fn check(stage: &str, status: Status) -> Result<(), String> {
    if status != 0 {
        return Err(format!("{stage} (OSStatus {status})"));
    }
    Ok(())
}

fn requirement(pin: &OsStr) -> Result<Owned, String> {
    let hex = pin
        .to_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("{PIN} must be exactly 40 hex digits"))?;
    // Pin to a trusted build supplied by the caller. Do not establish trust
    // by reading the expected value from the file under examination.
    let expression = CString::new(format!("cdhash H\"{hex}\"")).expect("ASCII hex");
    const UTF8: u32 = 0x0800_0100;
    // SAFETY: the input is a live NUL-terminated string. The compiler borrows
    // the CFString only for this call and returns an independently retained ref.
    unsafe {
        let text = Owned::new(CFStringCreateWithCString(
            ptr::null(),
            expression.as_ptr(),
            UTF8,
        ))?;
        Owned::copy("compiling build requirement", |out| {
            SecRequirementCreateWithString(text.0, 0, out)
        })
    }
}

fn image_id(disk: &Owned) -> Result<[u8; 20], String> {
    // SAFETY: the signing dictionary owns its CFData. Check the type and size
    // before copying bytes, and keep the dictionary live throughout the copy.
    unsafe {
        let info = Owned::copy("reading code identity", |out| {
            SecCodeCopySigningInformation(disk.0, 0, out)
        })?;
        let data = CFDictionaryGetValue(info.0, kSecCodeInfoUnique);
        if data.is_null() || CFGetTypeID(data) != CFDataGetTypeID() || CFDataGetLength(data) != 20 {
            return Err("missing or unsupported code identity".into());
        }
        let bytes = CFDataGetBytePtr(data);
        if bytes.is_null() {
            return Err("empty code identity".into());
        }
        let mut id = [0; 20];
        ptr::copy_nonoverlapping(bytes, id.as_mut_ptr(), id.len());
        Ok(id)
    }
}

fn measure(pin: Option<&OsStr>) -> Result<TbcVerifiedImage, String> {
    let required = pin.map(requirement).transpose()?;
    let req = required.as_ref().map_or(ptr::null(), |r| r.0);
    // SAFETY: the handles come from the respective Copy/Create calls and are
    // retained through both checks. Both validation APIs allow a null requirement.
    unsafe {
        let running = Owned::copy("locating running code", |out| SecCodeCopySelf(0, out))?;
        check(
            "running code signature or build mismatch",
            SecCodeCheckValidity(running.0, NO_NETWORK, req),
        )?;
        let disk = Owned::copy("locating signed image", |out| {
            SecCodeCopyStaticCode(running.0, 0, out)
        })?;
        check(
            "on-disk signature or build mismatch",
            SecStaticCodeCheckValidity(disk.0, STRICT | NO_NETWORK, req),
        )?;
        Ok(TbcVerifiedImage {
            cdhash: image_id(&disk)?,
            build_pinned: pin.is_some(),
        })
    }
}

pub(super) struct Startup {
    pub image: TbcVerifiedImage,
    pin: Option<std::ffi::OsString>,
}

pub(super) fn verify() -> Result<Startup, String> {
    let pin = std::env::var_os(PIN);
    Ok(Startup {
        image: measure(pin.as_deref())?,
        pin,
    })
}

pub(super) fn register(startup: Startup) -> Result<(), String> {
    // Preserve the original pin, including its absence. Do not let a later
    // environment change redefine which build the launcher trusts.
    let report = std::env::var_os("BENILLA_TBC_EXISTING_ONLY").is_some();
    benilla_app::install_tbc_image_check(std::sync::Arc::new(move || {
        let current = measure(startup.pin.as_deref()).map_err(|_| TbcIntegrityFailed)?;
        if current != startup.image {
            return Err(TbcIntegrityFailed);
        }
        if report {
            eprintln!("8606 local integrity: first Warden request, image rechecked and unchanged");
        }
        Ok(current)
    }))
    .map_err(|e| e.to_string())
}
