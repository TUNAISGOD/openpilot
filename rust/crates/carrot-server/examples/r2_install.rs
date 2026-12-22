//! Local-only signed r2 release installer. Does not stage a Git update.
use openpilot_jetlink::park;
use std::{path::Path, time::Duration};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [flag, id, folder] = args.as_slice() else {
        return Err("usage: r2_install --install-signed BASELINE DIRECTORY");
    };
    if flag != "--install-signed" {
        return Err("explicit signed installation required");
    }
    park::spawn();
    for _ in 0..60 {
        if park::r2::parked() {
            let (result, message) =
                openpilot_carrot_server::tools::install_parked_r2(Path::new(folder), id).await?;
            println!("{result} {message}");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("fresh Park, standstill, disengagement and JetlinkMode=0 required")
}
