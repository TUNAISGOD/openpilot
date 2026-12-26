//! One connection budget spans DNS, TCP and every TLS handshake operation.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use ureq::{
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
        transport::{ConnectionDetails, NextTimeout, Transport},
    },
};

#[derive(Clone, Debug, Default)]
pub(crate) struct ConnectDeadline(Arc<Mutex<Option<Instant>>>);
impl ConnectDeadline {
    pub(crate) fn resolver(&self, file: bool) -> DeadlineResolver {
        DeadlineResolver {
            deadline: self.clone(),
            file,
        }
    }
    pub(crate) fn connect(
        &self,
        details: &ConnectionDetails<'_>,
    ) -> Result<Option<Box<dyn Transport>>, ureq::Error> {
        let deadline = *self
            .0
            .lock()
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        openpilot_http_transport::hotspot::upload::direct(details, deadline)
    }
}
#[derive(Debug)]
pub(crate) struct DeadlineResolver {
    deadline: ConnectDeadline,
    file: bool,
}
impl Resolver for DeadlineResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        mut timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        if self.file {
            timeout = NextTimeout {
                after: Duration::from_secs(20).into(),
                reason: ureq::Timeout::Connect,
            };
        }
        let deadline = if timeout.after.is_not_happening() {
            None
        } else {
            Some(Instant::now() + *timeout.after)
        };
        *self
            .deadline
            .0
            .lock()
            .map_err(|error| std::io::Error::other(error.to_string()))? = deadline;
        DefaultResolver::default().resolve(uri, config, timeout)
    }
}
