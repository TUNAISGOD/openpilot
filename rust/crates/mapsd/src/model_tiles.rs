//! Keep cache I/O, network detection and remote transfers off the model loop.
//! Only bytes cross back: a result never carries an old pose or a route match.
use super::{monotonic, store_root, Arc, AtomicBool, Error, HybridTiles, Ordering, TileConfig};
use openpilot_mapsd::renderer::TileSource;
use std::{
    collections::VecDeque,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
};

type Key = (u8, u64, u64);
type Tile = Result<Option<Vec<u8>>, Error>;
// Retain every reply for a ramp batch plus the existing model viewport.
// Otherwise enqueueing the last tiles can evict the first pending replies.
const CAPACITY: usize = 4 + openpilot_mapsd::renderer::MAX_RAMP_TILES;

pub(super) struct ModelTiles {
    jobs: SyncSender<(Key, SyncSender<Tile>)>,
    pending: VecDeque<(Key, Receiver<Tile>)>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for ModelTiles {
    fn drop(&mut self) {
        // Never join a network worker on the model loop. On token rotation
        // finish at most the in-flight transfer, not the queued requests.
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl ModelTiles {
    pub(super) fn new(config: &TileConfig) -> Result<Self, Error> {
        let source = HybridTiles::new(&store_root(), config.connect(), Box::new(monotonic))?;
        Self::start(source)
    }

    fn start(mut source: impl TileSource + Send + 'static) -> Result<Self, Error> {
        let (jobs, work) = mpsc::sync_channel::<(Key, SyncSender<Tile>)>(CAPACITY);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        std::thread::Builder::new()
            .name("mapsd-vector".into())
            .spawn(move || {
                for ((z, x, y), reply) in work {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let tile = source.tile(z, x, y);
                    let _ = reply.try_send(tile);
                }
            })?;
        Ok(Self {
            jobs,
            pending: VecDeque::new(),
            cancelled,
        })
    }
}

impl TileSource for ModelTiles {
    fn tile(&mut self, z: u8, x: u64, y: u64) -> Tile {
        let key = (z, x, y);
        let stopped = || Error::Remote("vector tile worker stopped".into());
        if let Some(index) = self.pending.iter().position(|&(k, _)| k == key) {
            let result = match self.pending[index].1.try_recv() {
                Ok(tile) => tile,
                Err(TryRecvError::Empty) => return Err(Error::Pending),
                Err(TryRecvError::Disconnected) => Err(stopped()),
            };
            self.pending.remove(index);
            return result;
        }
        let (reply, result) = mpsc::sync_channel(1);
        match self.jobs.try_send((key, reply)) {
            Ok(()) => {
                // Drop replies for views we have already left. Their tiles
                // remain in the normal on-disk cache.
                if self.pending.len() == CAPACITY {
                    self.pending.pop_front();
                }
                self.pending.push_back((key, result));
                Err(Error::Pending)
            }
            Err(TrySendError::Full(_)) => Err(Error::Pending),
            Err(TrySendError::Disconnected(_)) => Err(stopped()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    struct Paused {
        started: mpsc::Sender<Key>,
        release: Receiver<Tile>,
    }

    impl TileSource for Paused {
        fn tile(&mut self, z: u8, x: u64, y: u64) -> Tile {
            self.started.send((z, x, y)).unwrap();
            self.release
                .recv_timeout(Duration::from_secs(3))
                .expect("blocked model loop")
        }
    }

    fn worker() -> (ModelTiles, Receiver<Key>, mpsc::Sender<Tile>) {
        let (started, keys) = mpsc::channel();
        let (send, release) = mpsc::channel();
        (
            ModelTiles::start(Paused { started, release }).unwrap(),
            keys,
            send,
        )
    }

    fn finish(tiles: &mut ModelTiles, x: u64) -> Tile {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match tiles.tile(15, x, 2) {
                Err(Error::Pending) => {
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
                result => return result,
            }
        }
    }

    #[test]
    fn network_waits_do_not_block_or_duplicate_the_same_tile() {
        let (mut tiles, keys, send) = worker();
        for _ in 0..100 {
            assert!(matches!(tiles.tile(15, 1, 2), Err(Error::Pending)));
        }
        assert_eq!(
            keys.recv_timeout(Duration::from_secs(2)).unwrap(),
            (15, 1, 2)
        );
        assert!(matches!(tiles.tile(15, 3, 2), Err(Error::Pending)));
        send.send(Ok(Some(vec![1]))).unwrap();
        assert_eq!(
            keys.recv_timeout(Duration::from_secs(2)).unwrap(),
            (15, 3, 2)
        );
        send.send(Ok(Some(vec![3]))).unwrap();
        assert_eq!(finish(&mut tiles, 3).unwrap(), Some(vec![3]));
        assert_eq!(finish(&mut tiles, 1).unwrap(), Some(vec![1]));
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn a_cold_ramp_batch_does_not_displace_viewport_or_earlier_ramp_jobs() {
        let (mut tiles, keys, send) = worker();
        let count = 4 + openpilot_mapsd::renderer::MAX_RAMP_TILES as u64;
        for x in 0..count {
            assert!(matches!(tiles.tile(15, x, 2), Err(Error::Pending)));
        }
        assert_eq!(tiles.pending.len(), count as usize);
        for x in 0..count {
            assert_eq!(
                keys.recv_timeout(Duration::from_secs(2)).unwrap(),
                (15, x, 2)
            );
            send.send(Ok(Some(vec![x as u8]))).unwrap();
        }
        for x in 0..count {
            assert_eq!(finish(&mut tiles, x).unwrap(), Some(vec![x as u8]));
        }
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn changing_source_drops_inflight_replies_and_preserves_real_failures() {
        let (mut old, keys, send) = worker();
        assert!(matches!(old.tile(15, 1, 2), Err(Error::Pending)));
        keys.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(old.tile(15, 3, 2), Err(Error::Pending)));
        drop(old);
        let mut tiles = ModelTiles::start(Offline).unwrap();
        send.send(Ok(Some(vec![1]))).unwrap();
        assert_eq!(
            keys.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(matches!(finish(&mut tiles, 1), Err(Error::Remote(_))));
    }

    struct Offline;
    impl TileSource for Offline {
        fn tile(&mut self, _: u8, _: u64, _: u64) -> Tile {
            Err(Error::Remote("network down".into()))
        }
    }
}
