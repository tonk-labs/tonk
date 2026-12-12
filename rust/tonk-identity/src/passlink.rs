//! Account-encrypted recovery of an issued open passlink.
use anyhow::{Context, Result, ensure};
use dialog_varsig::Did;
use serde::{Deserialize, Serialize};
use url::Url;
use zeroize::Zeroizing;

use crate::sealed::{AccountSeal, AccountSecretKey, Sealed};

/// The public address and its encrypted bearer fragment. Safe to sync in
/// the issuing account's directory. Never store the reconstructed address.
#[derive(Clone, Serialize, Deserialize)]
pub struct PasslinkBackup {
    address: Url,
    sealed: Vec<u8>,
}

impl PasslinkBackup {
    // Bind the public half as well: changing the origin must never cause the
    // recipient to append a valid bearer fragment to someone else's URL.
    fn binding(address: &Url, account: &Did, space: &Did, target: &str) -> Result<Did> {
        let bytes = serde_json::to_vec(&("tonk/passlink/v1", account, space, target, address))?;
        Ok(format!("did:tonk:{}", blake3::hash(&bytes).to_hex()).parse()?)
    }

    /// Seal the fragment of the exact address the issuer is handing out.
    pub fn seal(
        mut address: Url,
        account: &Did,
        space: &Did,
        target: &str,
        recipient: AccountSeal,
    ) -> Result<Self> {
        let mut seed = Zeroizing::new([0u8; 32]);
        let fragment = address
            .fragment()
            .context("open passlink has no fragment")?;
        ensure!(
            bs58::decode(fragment).onto(seed.as_mut_slice()).ok() == Some(32),
            "invalid open passlink fragment"
        );
        address.set_fragment(None);
        let binding = Self::binding(&address, account, space, target)?;
        let sealed = recipient.conceal(&seed, &binding)?.encode();
        Ok(Self { address, sealed })
    }

    /// Reassemble the original address after authenticating its account,
    /// space, invitation target, origin and route.
    pub fn open(
        &self,
        account: &Did,
        space: &Did,
        target: &str,
        key: AccountSecretKey<'_>,
    ) -> Result<Url> {
        let binding = Self::binding(&self.address, account, space, target)?;
        let seed = key.reveal(&Sealed::decode(&self.sealed)?, &binding)?;
        let mut url = self.address.clone();
        url.set_fragment(Some(&bs58::encode(seed.as_slice()).into_string()));
        Ok(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::AccountSecret;
    use dialog_varsig::Principal;

    #[test]
    fn only_the_issuing_account_can_restore_the_exact_passlink() {
        let owner = AccountSecret::generate().unwrap();
        let other = AccountSecret::generate().unwrap();
        let account = owner.secret().did();
        let space = other.secret().did();
        let fragment = bs58::encode([23u8; 32]).into_string();
        let url: Url = format!("https://example.org/space/{space}?via=hub#{fragment}")
            .parse()
            .unwrap();
        let backup = PasslinkBackup::seal(
            url.clone(),
            &account,
            &space,
            "first",
            owner.secret().into(),
        )
        .unwrap();
        let wire = serde_json::to_string(&backup).unwrap();
        assert!(!wire.contains(&fragment));
        let mut restored: PasslinkBackup = serde_json::from_str(&wire).unwrap();
        assert_eq!(
            restored
                .open(&account, &space, "first", owner.secret())
                .unwrap(),
            url
        );
        assert!(
            restored
                .open(&account, &space, "first", other.secret())
                .is_err()
        );
        assert!(
            restored
                .open(&account, &space, "other", owner.secret())
                .is_err()
        );
        restored.address.set_host(Some("other.example")).unwrap();
        assert!(
            restored
                .open(&account, &space, "first", owner.secret())
                .is_err()
        );
    }
}
