//! Bearer tokens live in the Windows Credential Manager (keyring `windows-native`
//! backend). SQLite stores only the opaque reference returned here.

const SERVICE: &str = "VoicePartner";
const PREFIX: &str = "keyring:VoicePartner:";

pub fn reference_for_server(server_id: &str) -> String {
    format!("{PREFIX}mcp:{server_id}")
}

fn entry(reference: &str) -> Result<keyring::Entry, String> {
    let user = reference
        .strip_prefix(PREFIX)
        .filter(|user| user.starts_with("mcp:"))
        .ok_or_else(|| "Unrecognised credential reference".to_string())?;
    keyring::Entry::new(SERVICE, user).map_err(|_| "Credential store unavailable".to_string())
}

pub fn store(reference: &str, secret: &str) -> Result<(), String> {
    entry(reference)?
        .set_password(secret)
        .map_err(|_| "Could not save the token to the Windows credential store".to_string())
}

pub fn load(reference: &str) -> Result<Option<String>, String> {
    match entry(reference)?.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("Could not read the token from the Windows credential store".into()),
    }
}

pub fn delete(reference: &str) -> Result<(), String> {
    match entry(reference)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("Could not delete the token from the Windows credential store".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_namespaced_and_validated() {
        let reference = reference_for_server("abc");
        assert_eq!(reference, "keyring:VoicePartner:mcp:abc");
        assert!(entry("keyring:Other:mcp:abc").is_err());
        assert!(entry("keyring:VoicePartner:provider:x").is_err());
    }
}
