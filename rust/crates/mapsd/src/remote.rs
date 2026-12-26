//! Remote archives for `HybridTiles`: Mapbox Streets v8 tiles when a token
//! is set (as carrot), otherwise a PMTiles archive at a configured URL read
//! by byte ranges. carrot's other remote, comma's tile API, would send the
//! dongle to comma's servers and is not used.
use crate::{
    pmtiles::{PmTiles, Source},
    tiles::Remote,
    Error,
};
use flate2::read::MultiGzDecoder;
use openpilot_navd::mapbox::{transport_error, Client};
use std::{io::Read, time::Duration};

const MAX_TILE_BYTES: u64 = 1 << 20;

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .max_redirects(5)
        .build()
        .into()
}

fn read_body(
    response: &mut ureq::http::Response<ureq::Body>,
    limit: u64,
) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(limit.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|e| Error::Remote(e.kind().to_string()))?;
    if out.len() as u64 > limit {
        return Err(Error::Remote("response exceeds its limit".into()));
    }
    Ok(out)
}

/// One pooled client per worker. Never include a token-bearing URL in errors.
pub(crate) struct TileClient(Client);

impl TileClient {
    pub(crate) fn new(timeout: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .proxy(None)
            .https_only(true)
            .http_status_as_error(false)
            .timeout_global(Some(timeout))
            .timeout_connect(Some(Duration::from_secs(3)))
            .max_redirects(5)
            .build();
        Self(Client::new(config.into()))
    }

    pub(crate) fn get(
        &mut self,
        url: &str,
        token: &str,
        limit: u64,
    ) -> Result<(u16, Vec<u8>), Error> {
        if token.is_empty() {
            return Err(Error::Remote("missing Mapbox token".into()));
        }
        let (status, bytes) = self
            .0
            .request(
                |agent| {
                    let mut response = agent.get(url).query("access_token", token).call()?;
                    let status = response.status().as_u16();
                    let mut bytes = Vec::new();
                    if status == 200 {
                        response
                            .body_mut()
                            .as_reader()
                            .take(limit + 1)
                            .read_to_end(&mut bytes)?;
                    }
                    Ok((status, bytes))
                },
                transport_error,
            )
            .map_err(|_| Error::Remote("Mapbox tiles unavailable".into()))?;
        if bytes.len() as u64 > limit {
            return Err(Error::Remote("response exceeds its limit".into()));
        }
        Ok((status, bytes))
    }
}

pub struct Mapbox {
    token: String,
    client: TileClient,
}

impl Mapbox {
    pub fn new(token: String) -> Self {
        Self {
            token: token.trim().to_owned(),
            client: TileClient::new(Duration::from_secs(8)),
        }
    }

    fn tile(status: u16, bytes: Vec<u8>) -> Result<Option<Vec<u8>>, Error> {
        match status {
            200 => {
                let tile = decoded(bytes)?;
                // Don't pin malformed or blank 200 responses in the 30-day disk cache.
                if tile.is_empty() || crate::vector_tile::decode_roads(&tile).is_err() {
                    return Err(Error::Remote("invalid Mapbox vector tile".into()));
                }
                Ok(Some(tile))
            }
            // Streets v8 uses 404 for an empty tile. It still covers this part of the map.
            404 => Ok(Some(Vec::new())),
            status => Err(Error::Remote(format!("Mapbox tiles answered {status}"))),
        }
    }
}

/// carrot 0bf62edd4: Mapbox may answer a gzip body; bound the decoded size
/// too (concatenated members included).
fn decoded(data: Vec<u8>) -> Result<Vec<u8>, Error> {
    if !data.starts_with(&[0x1f, 0x8b]) {
        return Ok(data);
    }
    let mut out = Vec::new();
    MultiGzDecoder::new(data.as_slice())
        .take(MAX_TILE_BYTES + 1)
        .read_to_end(&mut out)
        .map_err(|_| Error::Remote("Mapbox tiles unavailable".into()))?;
    if out.len() as u64 > MAX_TILE_BYTES {
        return Err(Error::Remote("response exceeds its limit".into()));
    }
    Ok(out)
}

impl Remote for Mapbox {
    fn reconnect(&mut self) {
        self.client = TileClient::new(Duration::from_secs(8));
    }

    fn version(&mut self) -> Result<Option<String>, Error> {
        Ok(None)
    }
    fn fetch(&mut self, z: u8, x: u64, y: u64) -> Result<Option<Vec<u8>>, Error> {
        let url = format!("https://api.mapbox.com/v4/mapbox.mapbox-streets-v8/{z}/{x}/{y}.mvt");
        let (status, bytes) = self.client.get(&url, &self.token, MAX_TILE_BYTES)?;
        Self::tile(status, bytes)
    }
}

/// A PMTiles archive read by HTTP range requests.
pub struct HttpRange {
    url: String,
    size: u64,
    etag: String,
    header: Option<Vec<u8>>,
    agent: ureq::Agent,
}

// A 206 with the right body length can still cover a different part of the map.
fn range_total(value: &str, first: u64, last: u64) -> Option<u64> {
    let (unit, range) = value.trim().split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (span, size) = range.trim().split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let size = size.parse::<u64>().ok()?;
    if start.parse::<u64>().ok()? != first || end.parse::<u64>().ok()? != last {
        return None;
    }
    (first <= last && last < size).then_some(size)
}

impl HttpRange {
    pub fn open(url: &str) -> Result<Self, Error> {
        let mut source = Self {
            url: url.to_owned(),
            size: 0,
            etag: String::new(),
            header: None,
            agent: agent(Duration::from_secs(10)),
        };
        // PmTiles::open reads this same header immediately after learning the size.
        source.header = Some(source.range(0, 127)?);
        Ok(source)
    }

    fn range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, Error> {
        let last = length
            .checked_sub(1)
            .and_then(|n| offset.checked_add(n))
            .ok_or(Error::Format("invalid map archive range"))?;
        if self.size != 0 && last >= self.size {
            return Err(Error::Format("range outside map archive"));
        }
        let mut request = self
            .agent
            .get(&self.url)
            .header("Range", &format!("bytes={offset}-{last}"))
            .header("Accept-Encoding", "identity");
        if !self.etag.is_empty() {
            request = request.header("If-Match", &self.etag);
        }
        let mut response = request
            .call()
            .map_err(|_| Error::Remote("map archive unavailable".into()))?;
        let status = response.status().as_u16();
        if status != 206 {
            return Err(Error::Remote(format!(
                "map archive range answered {status}"
            )));
        }
        let total = response
            .headers()
            .get("Content-Range")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| range_total(v, offset, last))
            .ok_or_else(|| Error::Remote("invalid map archive range".into()))?;
        let etag = response
            .headers()
            .get("ETag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let resized = self.size != 0 && total != self.size;
        if resized || (!self.etag.is_empty() && etag != self.etag.as_str()) {
            return Err(Error::Remote("map archive changed during read".into()));
        }
        if self.etag.is_empty() {
            etag.clone_into(&mut self.etag);
        }
        let data = read_body(&mut response, length)?;
        if data.len() as u64 != length {
            return Err(Error::Remote("truncated map archive range".into()));
        }
        self.size = total;
        Ok(data)
    }
}

impl Source for HttpRange {
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, Error> {
        if length == 0 {
            return Ok(Vec::new());
        }
        if let Some(header) = self.header.take() {
            if offset == 0 && length == header.len() as u64 {
                return Ok(header);
            }
        }
        self.range(offset, length)
    }
}

pub struct Archive {
    url: String,
    archive: Option<PmTiles<HttpRange>>,
}

impl Archive {
    pub fn new(url: String) -> Self {
        Self { url, archive: None }
    }
    fn open(&mut self) -> Result<&mut PmTiles<HttpRange>, Error> {
        if self.archive.is_none() {
            self.archive = Some(PmTiles::open(HttpRange::open(&self.url)?)?);
        }
        Ok(self.archive.as_mut().expect("opened"))
    }
}

impl Remote for Archive {
    fn reconnect(&mut self) {
        self.archive = None;
    }

    /// A new ETag (a newer build at the same URL) is a new version.
    fn version(&mut self) -> Result<Option<String>, Error> {
        // Reopen to learn the current ETag; directories are re-read for it.
        self.archive = None;
        let archive = self.open()?;
        Ok(Some(archive.source.etag_or_size()))
    }
    fn fetch(&mut self, z: u8, x: u64, y: u64) -> Result<Option<Vec<u8>>, Error> {
        let result = self.open()?.get(z, x, y);
        if result.is_err() {
            self.archive = None;
        }
        result
    }
}

impl HttpRange {
    fn etag_or_size(&self) -> String {
        if self.etag.is_empty() {
            format!("size{}", self.size)
        } else {
            self.etag.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;

    #[test]
    fn pasted_keys_are_trimmed_and_a_blank_key_cannot_issue_a_request() {
        assert_eq!(Mapbox::new(" \tpk.example\r\n".into()).token, "pk.example");
        let mut missing = Mapbox::new(" \n".into());
        assert!(missing.fetch(15, 1, 2).is_err());
        let mut panel = crate::display::Fetcher::new(" \r\n".into(), Default::default());
        assert_eq!(panel.token(), "");
        assert!(!panel.step(crate::display::Style::Satellite, 127., 37., 400., 0.));
    }

    #[test]
    fn only_valid_tiles_and_404_gaps_are_cacheable() {
        for status in [401, 403, 429, 503] {
            assert!(Mapbox::tile(status, Vec::new()).is_err());
        }
        assert_eq!(
            Mapbox::tile(404, b"not found".to_vec()).unwrap(),
            Some(vec![])
        );
        for bytes in [
            vec![],
            b"<html>login".to_vec(),
            vec![0x1a, 20, 1],
            vec![0x1f, 0x8b, 0],
        ] {
            assert!(Mapbox::tile(200, bytes).is_err());
        }
    }

    #[test]
    fn vector_gzip_members_share_one_decoded_limit() {
        let gzip = |data: &[u8]| {
            let mut out = GzEncoder::new(Vec::new(), Compression::fast());
            out.write_all(data).unwrap();
            out.finish().unwrap()
        };
        let tile = [0x1a, 0x06, 0x0a, 0x04, b'r', b'o', b'a', b'd'];
        let members = [gzip(&tile[..3]), gzip(&tile[3..])].concat();
        assert_eq!(Mapbox::tile(200, members).unwrap(), Some(tile.to_vec()));
        assert_eq!(
            Mapbox::tile(200, tile.to_vec()).unwrap(),
            Some(tile.to_vec())
        );
        let big = [gzip(&vec![0; MAX_TILE_BYTES as usize]), gzip(&[0])].concat();
        assert!(decoded(big).is_err());
    }

    #[test]
    fn only_the_requested_archive_bytes_can_be_used() {
        assert_eq!(range_total("bytes 0-126/500", 0, 126), Some(500));
        assert_eq!(range_total("Bytes 127-499/500", 127, 499), Some(500));
        for value in [
            "bytes 1-127/500",
            "bytes 0-125/500",
            "bytes 0-126/126",
            "bytes 0-126/*",
            "bytes */500",
            "items 0-126/500",
        ] {
            assert_eq!(range_total(value, 0, 126), None, "{value}");
        }
    }

    #[test]
    fn opening_an_archive_reuses_the_header_read_for_its_size() {
        let mut source = HttpRange {
            url: String::new(),
            size: 200,
            etag: "map".into(),
            header: Some(vec![42; 127]),
            agent: agent(Duration::from_secs(1)),
        };
        assert_eq!(source.read(0, 127).unwrap(), vec![42; 127]);
        assert!(source.header.is_none());
        assert!(source.read(199, 2).is_err());
        assert!(source.read(u64::MAX, 2).is_err());
    }
}
