//! Throwaway probe for issue #982:
//! Verifies Windows CNG `MS_PLATFORM_CRYPTO_PROVIDER` non-mutating `probe()` behavior
//! (`NCryptOpenStorageProvider` + `NCryptIsAlgSupported(BCRYPT_ECDSA_P256_ALGORITHM)`)
//! vs `Tbsi_GetDeviceInfo` / `Tbsi_Is_Tpm_Present` on GitHub Actions Windows VMs
//! (`windows-2025` x64 and `windows-11-arm` arm64) to confirm zero false positives.

#[cfg(windows)]
fn main() {
    use core::ffi::c_void;
    use core::mem::size_of;
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_ECDSA_P256_ALGORITHM, MS_PLATFORM_CRYPTO_PROVIDER, NCRYPT_KEY_HANDLE,
        NCRYPT_PROV_HANDLE, NCRYPT_SILENT_FLAG, NCryptCreatePersistedKey, NCryptDeleteKey,
        NCryptFinalizeKey, NCryptFreeObject, NCryptIsAlgSupported, NCryptOpenStorageProvider,
    };
    use windows_sys::Win32::System::TpmBaseServices::{
        TBS_SUCCESS, TPM_DEVICE_INFO, Tbsi_GetDeviceInfo, Tbsi_Is_Tpm_Present,
    };

    println!("arch = {}", std::env::consts::ARCH);

    unsafe {
        let present = Tbsi_Is_Tpm_Present();
        println!("Tbsi_Is_Tpm_Present() = {present}");

        let mut info = TPM_DEVICE_INFO::default();
        let tbs_rc = Tbsi_GetDeviceInfo(
            size_of::<TPM_DEVICE_INFO>() as u32,
            (&mut info as *mut TPM_DEVICE_INFO).cast::<c_void>(),
        );
        println!(
            "Tbsi_GetDeviceInfo() = 0x{tbs_rc:08x} (TBS_SUCCESS={}) | structVersion={}, tpmVersion={}, tpmInterfaceType={}, tpmImpRevision={}",
            tbs_rc == TBS_SUCCESS,
            info.structVersion,
            info.tpmVersion,
            info.tpmInterfaceType,
            info.tpmImpRevision
        );

        let mut h_prov: NCRYPT_PROV_HANDLE = 0;
        let open_hr = NCryptOpenStorageProvider(&mut h_prov, MS_PLATFORM_CRYPTO_PROVIDER, 0);
        println!(
            "NCryptOpenStorageProvider(MS_PLATFORM_CRYPTO_PROVIDER) = 0x{:08x} (h_prov=0x{h_prov:x})",
            open_hr as u32
        );

        if open_hr != 0 {
            println!("Provider open failed; probe() cleanly rejects without false positive.");
            return;
        }

        let alg_hr_0 = NCryptIsAlgSupported(h_prov, BCRYPT_ECDSA_P256_ALGORITHM, 0);
        println!(
            "NCryptIsAlgSupported(ECDSA_P256, flags=0) = 0x{:08x}",
            alg_hr_0 as u32
        );

        let alg_hr_silent =
            NCryptIsAlgSupported(h_prov, BCRYPT_ECDSA_P256_ALGORITHM, NCRYPT_SILENT_FLAG);
        println!(
            "NCryptIsAlgSupported(ECDSA_P256, flags=NCRYPT_SILENT_FLAG) = 0x{:08x}",
            alg_hr_silent as u32
        );

        // Also test key creation + finalization so we know if alg_hr_0 == 0 was a false positive
        // on a no-TPM VM or a genuine working vTPM!
        let mut key_name: Vec<u16> = format!("ai.shaman.probe-982-{}", std::process::id())
            .encode_utf16()
            .chain(core::iter::once(0))
            .collect();
        let mut h_key: NCRYPT_KEY_HANDLE = 0;
        let create_hr = NCryptCreatePersistedKey(
            h_prov,
            &mut h_key,
            BCRYPT_ECDSA_P256_ALGORITHM,
            key_name.as_mut_ptr(),
            0,
            0,
        );
        println!(
            "NCryptCreatePersistedKey(ECDSA_P256) = 0x{:08x} (h_key=0x{h_key:x})",
            create_hr as u32
        );
        if create_hr == 0 && h_key != 0 {
            let fin_hr = NCryptFinalizeKey(h_key, NCRYPT_SILENT_FLAG);
            println!(
                "NCryptFinalizeKey(NCRYPT_SILENT_FLAG) = 0x{:08x}",
                fin_hr as u32
            );
            if fin_hr == 0 {
                let del_hr = NCryptDeleteKey(h_key, NCRYPT_SILENT_FLAG);
                println!("NCryptDeleteKey() = 0x{:08x}", del_hr as u32);
                if del_hr != 0 {
                    let _ = NCryptFreeObject(h_key);
                }
            } else {
                let _ = NCryptFreeObject(h_key);
            }
        }

        let _ = NCryptFreeObject(h_prov);
    }
}

#[cfg(not(windows))]
fn main() {
    println!("not Windows");
}
