//! The DNS, TCP, SOCKS and TLS stages share one connection deadline.
use super::socks;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, NextTimeout, RustlsConnector, TcpConnector, Transport,
};

pub(super) fn connect(
    details: &ConnectionDetails<'_>,
    deadline: Option<Instant>,
    direct_addrs: Option<ureq::unversioned::resolver::ResolvedSocketAddrs>,
    // Set for the phone gateway, to report whether the proxy itself answered.
    phone: Option<&mut bool>,
) -> Result<Option<Box<dyn Transport>>, ureq::Error> {
    let timeout = remaining(deadline, details.timeout)?;
    let mut details = ConnectionDetails {
        uri: details.uri,
        addrs: direct_addrs.unwrap_or_else(|| details.addrs.clone()),
        config: details.config,
        request_level: details.request_level,
        resolver: details.resolver,
        now: details.now,
        timeout,
        current_time: details.current_time.clone(),
        run_connector: details.run_connector.clone(),
    };
    if phone.is_some() {
        // A dropped hotspot must not consume the entire budget before direct DNS.
        details.timeout.after = timeout.after.min(Duration::from_millis(500).into());
    }
    let tcp = TcpConnector::default().connect(&details, None::<()>)?;
    details.timeout = remaining(deadline, timeout)?;
    let active = Arc::new(AtomicBool::new(true));
    let tcp = tcp.map(|inner| DeadlineTransport {
        inner: Box::new(inner),
        deadline,
        active: active.clone(),
    });
    let tcp = match phone {
        Some(greeted) => socks::negotiate(&details, tcp, greeted)?,
        None => tcp,
    };
    let result = RustlsConnector::default().connect(&details, tcp);
    active.store(false, Ordering::Release);
    remaining(deadline, details.timeout)?;
    Ok(result?.map(|inner| Box::new(inner) as Box<dyn Transport>))
}

pub(super) fn remaining(
    deadline: Option<Instant>,
    mut timeout: NextTimeout,
) -> Result<NextTimeout, ureq::Error> {
    if let Some(deadline) = deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ureq::Error::Timeout(timeout.reason));
        }
        timeout.after = timeout.after.min(remaining.into());
    }
    Ok(timeout)
}
#[derive(Debug)]
struct DeadlineTransport {
    inner: Box<dyn Transport>,
    deadline: Option<Instant>,
    active: Arc<AtomicBool>,
}
impl DeadlineTransport {
    fn timeout(&self, timeout: NextTimeout) -> Result<NextTimeout, ureq::Error> {
        if self.active.load(Ordering::Acquire) {
            remaining(self.deadline, timeout)
        } else {
            Ok(timeout)
        }
    }
}
impl Transport for DeadlineTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }
    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let timeout = self.timeout(timeout)?;
        self.inner.transmit_output(amount, timeout)
    }
    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let timeout = self.timeout(timeout)?;
        self.inner.await_input(timeout)
    }
    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }
    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}
