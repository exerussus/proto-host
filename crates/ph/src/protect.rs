//! Защита ключей в ph.json. На Windows — DPAPI (расшифровать может только этот пользователь на этом ПК),
//! в файле значение вида `dpapi:<base64>`. На Linux файл доступен только владельцу (0600), ключ лежит как есть.

use crate::error::Result;

const PREFIX: &str = "dpapi:";

pub fn protect(plain: &str) -> Result<String> {
    if plain.is_empty() {
        return Ok(String::new());
    }
    imp::protect(plain)
}

pub fn unprotect(stored: &str) -> Result<String> {
    match stored.strip_prefix(PREFIX) {
        Some(data) => imp::unprotect(data),
        None => Ok(stored.to_string()),
    }
}

#[cfg(windows)]
mod imp {
    use super::PREFIX;
    use crate::error::{PhError, Result};
    use base64::Engine;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    pub fn protect(plain: &str) -> Result<String> {
        let mut data = plain.as_bytes().to_vec();
        let out = call(&mut data, true).ok_or_else(|| PhError::new("не удалось зашифровать ключ (DPAPI)"))?;
        Ok(format!("{PREFIX}{}", base64::engine::general_purpose::STANDARD.encode(out)))
    }

    pub fn unprotect(data: &str) -> Result<String> {
        let mut bytes = base64::engine::general_purpose::STANDARD
            .decode(data.trim())
            .map_err(|_| PhError::new("ключ в ph.json испорчен"))?;
        let out = call(&mut bytes, false).ok_or_else(|| {
            PhError::new("ключ в ph.json зашифрован другим пользователем Windows: войдите заново (ph login)")
        })?;
        String::from_utf8(out).map_err(|_| PhError::new("ключ в ph.json испорчен"))
    }

    fn call(data: &mut [u8], encrypt: bool) -> Option<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_mut_ptr() };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        // SAFETY: входной буфер жив на время вызова; выходной выделяет система, освобождаем через LocalFree.
        unsafe {
            let ok = if encrypt {
                CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
            } else {
                CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
            };
            if ok == 0 || output.pbData.is_null() {
                return None;
            }
            let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData as _);
            Some(result)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::error::{PhError, Result};

    pub fn protect(plain: &str) -> Result<String> {
        Ok(plain.to_string())
    }

    pub fn unprotect(_data: &str) -> Result<String> {
        Err(PhError::new(
            "ключ в ph.json зашифрован на Windows (DPAPI): здесь его не прочитать, войдите заново (ph login)",
        ))
    }
}
