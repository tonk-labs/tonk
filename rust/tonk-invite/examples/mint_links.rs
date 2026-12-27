//! Mint tool connection links to a space made up here, for a local trial:
//! `mint_links <service origin> <how many>`. Prints the space's DID, then
//! one link a line.
#[cfg(not(target_arch = "wasm32"))]
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    use dialog_credentials::{Ed25519Signer, Signer};
    use dialog_ucan_core::{
        DelegationBuilder, DelegationChain,
        time::{Duration, SystemTime, Timestamp},
    };
    use dialog_varsig::Principal as _;
    use std::collections::BTreeMap;
    use tonk_invite::connection::{AgentInvite, candidate_build_scopes};

    let mut args = std::env::args().skip(1);
    let origin = args.next().expect("the service's origin");
    let count: usize = args.next().expect("how many links").parse()?;
    let remote: url::Url = format!("{origin}/ucan/").parse()?;
    let owner = Ed25519Signer::generate().await?;
    println!("{}", owner.did());
    let scopes = candidate_build_scopes(&owner.did());
    for index in 0..count {
        let seed = [60 + index as u8; 32];
        let recipient = Ed25519Signer::import(&seed).await?;
        let mut chains = Vec::new();
        for scope in &scopes {
            let grant = DelegationBuilder::new()
                .issuer(Signer::from(owner.clone()))
                .audience(&recipient.did())
                .subject(scope.subject.clone())
                .command(scope.command.0.clone())
                .policy(scope.policy())
                .expiration(Timestamp::new(
                    SystemTime::now() + Duration::from_secs(90 * 86400),
                )?)
                .meta(BTreeMap::from([(
                    tonk_invite::HOME_ADDRESS.into(),
                    ipld_core::ipld::Ipld::String(remote.to_string()),
                )]))
                .try_build()
                .await?;
            chains.push(DelegationChain::new(grant));
        }
        let invite = AgentInvite::new(seed, chains, &scopes, &remote, Timestamp::now()).await?;
        println!("{}", invite.to_url(&format!("{origin}/agent/"))?);
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn main() {}
