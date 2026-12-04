#![cfg(target_os = "macos")]

use std::ffi::c_void;
use std::ptr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnclaveError {
    pub domain_kind: i32,
    pub code: i32,
    pub underlying: i32,
}

unsafe extern "C" {
    fn shaman_se_is_available() -> bool;
    fn shaman_se_generate(
        out_handle: *mut *mut c_void,
        out_blob: *mut u8,
        blob_cap: usize,
        out_blob_len: *mut usize,
        err_domain: *mut i32,
        err_code: *mut i32,
        err_underlying: *mut i32,
    ) -> i32;
    fn shaman_se_load(
        blob: *const u8,
        blob_len: usize,
        out_handle: *mut *mut c_void,
        err_domain: *mut i32,
        err_code: *mut i32,
        err_underlying: *mut i32,
    ) -> i32;
    fn shaman_se_public_key_der(
        handle: *mut c_void,
        out_der: *mut u8,
        der_cap: usize,
        out_der_len: *mut usize,
    ) -> i32;
    fn shaman_se_sign(
        handle: *mut c_void,
        msg: *const u8,
        msg_len: usize,
        out_sig: *mut u8,
        sig_cap: usize,
        out_sig_len: *mut usize,
        err_domain: *mut i32,
        err_code: *mut i32,
        err_underlying: *mut i32,
    ) -> i32;
    fn shaman_se_free(handle: *mut c_void);
}

pub fn is_available() -> bool {
    unsafe { shaman_se_is_available() }
}

pub struct EnclaveKey {
    handle: *mut c_void,
}

unsafe impl Send for EnclaveKey {}
unsafe impl Sync for EnclaveKey {}

impl Drop for EnclaveKey {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { shaman_se_free(self.handle) };
        }
    }
}

impl EnclaveKey {
    pub fn generate() -> Result<(Self, Vec<u8>), EnclaveError> {
        let mut handle = ptr::null_mut();
        let mut blob = vec![0u8; 1024];
        let mut blob_len = 0usize;
        let (mut d, mut c, mut u) = (0, 0, 0);
        let rc = unsafe {
            shaman_se_generate(
                &mut handle,
                blob.as_mut_ptr(),
                blob.len(),
                &mut blob_len,
                &mut d,
                &mut c,
                &mut u,
            )
        };
        if rc != 0 {
            return Err(EnclaveError {
                domain_kind: d,
                code: c,
                underlying: u,
            });
        }
        blob.truncate(blob_len);
        Ok((Self { handle }, blob))
    }

    pub fn load(blob: &[u8]) -> Result<Self, EnclaveError> {
        let mut handle = ptr::null_mut();
        let (mut d, mut c, mut u) = (0, 0, 0);
        let rc = unsafe {
            shaman_se_load(blob.as_ptr(), blob.len(), &mut handle, &mut d, &mut c, &mut u)
        };
        if rc != 0 {
            return Err(EnclaveError {
                domain_kind: d,
                code: c,
                underlying: u,
            });
        }
        Ok(Self { handle })
    }

    pub fn public_key_spki_der(&self) -> Vec<u8> {
        let mut der = vec![0u8; 128];
        let mut len = 0usize;
        let rc = unsafe { shaman_se_public_key_der(self.handle, der.as_mut_ptr(), der.len(), &mut len) };
        assert_eq!(rc, 0);
        der.truncate(len);
        der
    }

    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, EnclaveError> {
        let mut sig = vec![0u8; 128];
        let mut len = 0usize;
        let (mut d, mut c, mut u) = (0, 0, 0);
        let rc = unsafe {
            shaman_se_sign(
                self.handle,
                message.as_ptr(),
                message.len(),
                sig.as_mut_ptr(),
                sig.len(),
                &mut len,
                &mut d,
                &mut c,
                &mut u,
            )
        };
        if rc != 0 {
            return Err(EnclaveError {
                domain_kind: d,
                code: c,
                underlying: u,
            });
        }
        sig.truncate(len);
        Ok(sig)
    }
}
