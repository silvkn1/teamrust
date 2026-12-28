//! Windows Hello as a second way to unlock. Both calls block: run them off the UI thread.

#[cfg(windows)]
pub fn available() -> bool {
    use windows::Security::Credentials::UI::{
        UserConsentVerifier, UserConsentVerifierAvailability,
    };
    UserConsentVerifier::CheckAvailabilityAsync()
        .and_then(|operation| operation.join())
        .is_ok_and(|state| state == UserConsentVerifierAvailability::Available)
}

/// True only for `Verified`: a cancel, a failure and every other result are false.
#[cfg(windows)]
pub fn verify(window: isize, message: &str) -> bool {
    use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
    use windows::core::{HSTRING, factory};
    use windows_future::IAsyncOperation;

    let result =
        factory::<UserConsentVerifier, IUserConsentVerifierInterop>().and_then(|interop| {
            // SAFETY: the handle belongs to a window of this process.
            let operation: IAsyncOperation<UserConsentVerificationResult> = unsafe {
                interop.RequestVerificationForWindowAsync(
                    HWND(window as *mut core::ffi::c_void),
                    &HSTRING::from(message),
                )
            }?;
            operation.join()
        });
    result.is_ok_and(|result| result == UserConsentVerificationResult::Verified)
}

#[cfg(not(windows))]
pub fn available() -> bool {
    false
}

#[cfg(not(windows))]
pub fn verify(_window: isize, _message: &str) -> bool {
    false
}
