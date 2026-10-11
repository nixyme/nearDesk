//! Cross-language publisher integration harness. This example is never shipped in the client.
use neardesk_update::{EncoderInput, HotGeneration, HotSlot, Result, Store, VerifiedRelease};
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 4 {
        return Err(
            "usage: verify_publications PUBLIC_KEY_RAW STORE RELEASE_ONE RELEASE_TWO".into(),
        );
    }
    let key: [u8; 32] = fs::read(&args[0])?
        .try_into()
        .map_err(|_| "public key must contain 32 bytes")?;
    let store = Store::open(&PathBuf::from(&args[1]))?;
    let slot = HotSlot::default();
    let pid = std::process::id();
    let mut retained = None;
    let mut first = None;
    for (index, directory) in args[2..].iter().enumerate() {
        let directory = PathBuf::from(directory);
        let bytes = fs::read(directory.join("manifest.json"))?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let release = VerifiedRelease::verify_with_key(&bytes, &key, "windows-x86_64", now)?;
        let root = store.stage(&release, |file| {
            Ok(Box::new(fs::File::open(
                directory.join("objects").join(&file.sha256),
            )?))
        })?;
        let next = HotGeneration::prepare(&root, &release, "1.5.0")?;
        store.begin_activation(&release)?;
        let old = slot.replace(Some(Arc::new(next)));
        store.confirm_activation(&release)?;
        let mask = slot
            .snapshot()
            .ok_or("no active plugin")?
            .evaluate(EncoderInput::default())?;
        if mask != index as u8 + 1 || std::process::id() != pid {
            return Err("hot activation did not take effect".into());
        }
        if index == 0 {
            first = Some(release);
        } else {
            retained = old;
        }
        println!(
            "sequence={} mask={mask} pid={pid}",
            store.active()?.ok_or("missing active pointer")?.sequence
        );
    }
    if retained
        .ok_or("old generation was lost")?
        .evaluate(EncoderInput::default())?
        != 1
    {
        return Err("old in-flight call changed behavior".into());
    }
    let first = first.ok_or("first release missing")?;
    if store
        .stage(&first, |_| Err("must reject before downloading".into()))
        .is_ok()
    {
        return Err("old release was accepted".into());
    }
    println!("PASS signed publisher bytes, Windows staging, hot code switch, old reader, replay rejection");
    Ok(())
}
