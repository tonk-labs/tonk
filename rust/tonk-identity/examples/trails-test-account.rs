//! Disposable account for browser/sync.test.cjs. Only the test devices receive
//! delegations. The freshly generated root is discarded on exit.
use dialog_credentials::Ed25519Signer;
use dialog_varsig::Principal;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let root = Ed25519Signer::generate().await?;
    let mut grants = vec![];
    for device in std::env::args().skip(1) {
        let grant =
            tonk_identity::delegation::mint_device_delegation(root.clone(), &device.parse()?)
                .await?;
        grants.push(serde_json::json!({
            "rootDid": root.did().to_string(),
            "credentialId": "trails-test",
            "delegationHex": hex::encode(grant.to_bytes()?),
        }));
    }
    println!("{}", serde_json::to_string(&grants)?);
    Ok(())
}
