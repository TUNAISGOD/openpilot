//! The web of a TUNA device, on the port that the previous web used to have. The
//! package of the checkout installs, verifies and undoes this web together with
//! everything else, so there is no release store of its own.
use super::{live, preview, service};
use std::{
    env, io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
};

pub(crate) async fn run(mut args: impl Iterator<Item = String>) -> io::Result<()> {
    let (mut port, mut old, mut root) = (7000, 7001, PathBuf::from("/data/carrot"));
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| io::Error::other("missing option value"))?;
        match flag.as_str() {
            "--port" => port = value.parse().map_err(io::Error::other)?,
            "--old" => old = value.parse().map_err(io::Error::other)?,
            "--root" => root = value.into(),
            _ => return Err(io::Error::other(format!("unknown option {flag}"))),
        }
    }
    if port == old || !root.is_absolute() {
        return Err(io::Error::other("invalid web options"));
    }
    std::fs::create_dir_all(&root)?;
    let paths = preview::Paths::new(&root)?;
    let settings = paths
        .repository
        .join("openpilot/selfdrive/carrot_settings.json");
    // The TUNA installer authenticates these as part of the same generation.
    // On a partial update the legacy web must remain reachable.
    let catalog = std::fs::read(&settings)?;
    if super::verify::digest(&catalog) != super::verify::digest(super::install::contract::CATALOG) {
        return Err(io::Error::other("Carrot settings do not match this web"));
    }
    let pages = env::current_exe()?.with_file_name("static");
    for entry in ["index.html", "intro.html"] {
        if !pages.join(entry).is_file() {
            return Err(io::Error::other("incomplete Carrot Web assets"));
        }
    }
    carrot_web::load_catalog(&[&settings])?;
    let temporary = paths.system.join("tmp");
    let collector = env::current_exe()?.with_file_name("carrot-collector");
    let readers =
        (collector.is_file() && live::selected(&root)).then(|| temporary.join("carrot_web_live"));
    let listener = service::bind((Ipv4Addr::UNSPECIFIED, port).into())?;
    let address = (Ipv4Addr::LOCALHOST, port).into();
    let host = preview::host(&root, address, readers, Some(old))?;
    println!("[carrot_web] new web on port {port}, previous web on {old}");
    let lock: &Path = &temporary.join("carrot_web_maintenance.lock");
    service::serve_ready(lock, listener, host, crate::shutdown()?).await
}
