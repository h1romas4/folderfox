//! Generic passwords in the user's login Keychain. Only the reference goes
//! into clouds.json. All Security.framework calls run off the UI thread.

use crate::i18n::tr;
#[cfg(target_os = "macos")]
use crate::i18n::trf;

#[cfg(target_os = "macos")]
const SERVICE: &str = "io.github.kitsuneorg.FolderFox.cloud";

fn reference(id: &str) -> Result<String, String> {
    if id.is_empty() || id.contains('\0') {
        return Err(tr("Неверная ссылка на запись в Связке ключей.").into());
    }
    Ok(format!("{}{id}", crate::cloud_store::MACOS_KEYCHAIN_PREFIX))
}

fn owns_reference(id: &str, stored: &str) -> bool {
    reference(id).is_ok_and(|token| token == stored)
}

#[cfg(target_os = "macos")]
pub fn protect_secret(id: &str, secret: &str) -> Result<String, String> {
    let token = reference(id)?;
    security_framework::passwords::set_generic_password(SERVICE, id, secret.as_bytes())
        .map_err(|e| trf("Ошибка записи в Связку ключей (OSStatus {})", &[&e.code()]))?;
    Ok(token)
}

#[cfg(target_os = "macos")]
pub fn unprotect_secret(id: &str, stored: &str) -> Result<String, String> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    if !owns_reference(id, stored) {
        return Err(tr("Неверная ссылка на запись в Связке ключей.").into());
    }
    let bytes = security_framework::passwords::get_generic_password(SERVICE, id)
        .map_err(|e| trf("Ошибка чтения из Связки ключей (OSStatus {})", &[&e.code()]))?;
    String::from_utf8(bytes).map_err(|_| tr("Недопустимое значение в Связке ключей.").into())
}

#[cfg(target_os = "macos")]
pub fn clear_secret(id: &str, stored: &str) -> Result<(), String> {
    if owns_reference(id, stored) {
        match security_framework::passwords::delete_generic_password(SERVICE, id) {
            Ok(()) => {}
            Err(e) if e.code() == -25300 => {} // errSecItemNotFound
            Err(e) => {
                return Err(trf(
                    "Профиль удалён, но запись осталась в Связке ключей (OSStatus {})",
                    &[&e.code()],
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_bound_to_a_nonempty_account_and_backend() {
        let token = reference("a").unwrap();
        assert!(owns_reference("a", &token));
        assert!(!owns_reference("b", &token));
        assert!(!owns_reference("a", "secret-tool:a"));
        assert!(!owns_reference("a", "unprotected"));
        assert!(!owns_reference("", "folderfox-keychain:"));
        assert!(reference("a\0b").is_err());
    }
}
