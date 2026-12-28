use crate::{
    api_url,
    compatibility::{or_empty, remote_size, truncate, truth},
    http::{auth, Body, Client, Replayable, Request},
    Error,
};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read, Seek},
    path::Path,
    time::Duration,
};
pub const CHUNK_SIZE: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Progress<'a> {
    pub filename: &'a str,
    pub sent: u64,
    pub size: u64,
    pub chunk: usize,
}
pub type ProgressCallback<'a> = dyn FnMut(Progress<'_>) -> Result<(), Error> + 'a;
#[derive(Default)]
pub struct Observer<'a> {
    pub cancel: Option<&'a mut dyn FnMut() -> bool>,
    pub progress: Option<&'a mut ProgressCallback<'a>>,
}
impl Observer<'_> {
    pub(crate) fn check(&mut self) -> Result<(), Error> {
        if self.cancel.as_mut().is_some_and(|callback| callback()) {
            Err(Error::Canceled)
        } else {
            Ok(())
        }
    }
    pub(crate) fn progress(&mut self, progress: Progress<'_>) -> Result<(), Error> {
        match &mut self.progress {
            Some(callback) => callback(progress),
            None => Ok(()),
        }
    }
}
pub struct FolderUpload<'a> {
    pub local_folder: &'a Path,
    pub directory: &'a str,
    pub remote_path: &'a str,
    pub base_url: &'a str,
    pub token: &'a str,
    pub filenames: Option<&'a [String]>,
}
impl FolderUpload<'_> {
    fn entries(&self, opened: bool) -> Result<Vec<String>, Error> {
        if let Some(filenames) = self.filenames {
            let mut seen = HashSet::new();
            let mut entries = Vec::new();
            for name in filenames {
                if name.is_empty()
                    || [".", ".."].contains(&name.as_str())
                    || name.contains(['/', '\\'])
                {
                    return Err(Error::InvalidFilename);
                }
                if seen.contains(name) {
                    continue;
                }
                if !opened && !self.local_folder.join(name).is_file() {
                    return Err(Error::MissingFile(name.clone()));
                }
                seen.insert(name);
                entries.push(name.clone());
            }
            Ok(entries)
        } else if opened {
            Err(Error::InvalidFilename)
        } else {
            let mut entries = Vec::new();
            for entry in fs::read_dir(self.local_folder).map_err(Error::Folder)? {
                let entry = entry.map_err(Error::Folder)?;
                if entry.file_type().map_err(Error::Folder)?.is_file() {
                    entries.push(
                        entry
                            .file_name()
                            .into_string()
                            .map_err(|_| Error::FilenameEncoding)?,
                    );
                }
            }
            entries.sort();
            Ok(entries)
        }
    }
    pub fn run(&self, observer: &mut Observer<'_>) -> Result<bool, Error> {
        self.transfer(None, observer)
    }
    /// Use only the supplied descriptors for the default receiver, including
    /// on retries. Do not enumerate or reopen the local folder.
    pub fn run_opened(
        &self,
        files: &[(File, u64)],
        observer: &mut Observer<'_>,
    ) -> Result<bool, Error> {
        if self.base_url != crate::DEFAULT_WEB_UPLOAD_URL {
            return Err(Error::InvalidBaseUrl);
        }
        self.transfer(Some(files), observer)
    }
    fn transfer(
        &self,
        opened: Option<&[(File, u64)]>,
        observer: &mut Observer<'_>,
    ) -> Result<bool, Error> {
        observer.check()?;
        let entries = self.entries(opened.is_some())?;
        if opened.is_some_and(|files| files.is_empty() || files.len() != entries.len()) {
            return Err(Error::InvalidFilename);
        }
        if self.token.is_empty() {
            return Err(Error::MissingSession);
        }
        let client = if opened.is_some() {
            Client::file().without_redirects()
        } else {
            Client::file()
        };
        for (index, filename) in entries.into_iter().enumerate() {
            let path = self.local_folder.join(&filename);
            let url = api_url(
                self.base_url,
                &["upload", self.directory, self.remote_path, &filename],
            )?;
            let source = opened.map(|files| &files[index]);
            let size = match source {
                Some((_, size)) => *size,
                None => fs::metadata(&path)?.len(),
            };
            let mut attempt = 0;
            loop {
                observer.check()?;
                let mut stream = Stream::new(&path, observer, &filename, size);
                if let Some((file, _)) = source {
                    if file.metadata()?.len() != size {
                        return Err(Error::Source("upload file size changed".into()));
                    }
                    let mut file = file.try_clone()?;
                    file.rewind()?;
                    stream.file = Some(file);
                }
                // With Content-Length: 0 the HTTP client need never read the body.
                let ready = if size == 0 { stream.start() } else { Ok(()) };
                let mut headers = auth(self.token);
                headers.insert("Content-Type".into(), "application/octet-stream".into());
                headers.insert("X-File-Size".into(), size.to_string());
                let response = ready.and_then(|()| {
                    client.request(
                        Request {
                            url: &url,
                            method: ureq::http::Method::PUT,
                            headers,
                        },
                        Body::Stream(&mut stream),
                    )
                });
                let sent = stream.sent;
                let response = match stream.error.take() {
                    Some(error) => Err(error),
                    None => response,
                };
                let delay = retry_delay(&response, attempt);
                let result = response.and_then(|response| {
                    let (text, body) = response.mapping()?;
                    if !(200..300).contains(&response.status) || !body.get("ok").is_some_and(truth)
                    {
                        let error = or_empty(body.get("error"))?;
                        return Err(Error::Source(format!(
                            "HTTP {}: {}",
                            response.status,
                            truncate(if error.is_empty() { &text } else { &error }, 200)
                        )));
                    }
                    let remote = remote_size(body.get("size"))?;
                    if sent != size {
                        return Err(Error::Source(format!(
                            "incomplete upload for {filename}: sent {sent}, expected {size}"
                        )));
                    }
                    if remote != i128::from(sent) {
                        return Err(Error::Source(format!(
                            "size mismatch for {filename}: sent {sent}, remote {remote}"
                        )));
                    }
                    Ok(())
                });
                let Err(source) = result else { break };
                if matches!(source, Error::Canceled) {
                    return Err(Error::Canceled);
                }
                observer.check()?;
                let Some(delay) = delay else {
                    return Err(Error::File {
                        filename,
                        source: Box::new(source),
                    });
                };
                wait_for_retry(observer, delay)?;
                attempt += 1;
            }
            observer.check()?;
        }
        Ok(true)
    }
}
// Count all previous attempts, even if the failure changes between requests.
fn retry_delay(response: &Result<crate::Response, Error>, attempt: usize) -> Option<Duration> {
    let seconds = match response {
        Ok(response) if response.status == 429 => {
            let fallback = *[5, 12, 20].get(attempt)?;
            response
                .headers
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| value.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|value| value.parse::<u64>().ok())
                .map(|value| value.clamp(1, 30))
                .unwrap_or(fallback)
        }
        Ok(crate::Response {
            status: 408 | 502..=504,
            ..
        })
        | Err(Error::Io(_) | Error::Http(_) | Error::UploadTransport(_)) => *[2, 5].get(attempt)?,
        _ => return None,
    };
    Some(Duration::from_secs(seconds))
}

fn wait_for_retry(observer: &mut Observer<'_>, mut delay: Duration) -> Result<(), Error> {
    while !delay.is_zero() {
        observer.check()?;
        let slice = delay.min(Duration::from_millis(100));
        #[cfg(not(test))]
        std::thread::sleep(slice);
        delay -= slice;
    }
    observer.check()
}

struct Stream<'a, 'b> {
    path: &'a Path,
    file: Option<File>,
    observer: &'a mut Observer<'b>,
    filename: &'a str,
    size: u64,
    sent: u64,
    started: bool,
    ended: bool,
    error: Option<Error>,
}
impl Replayable for Stream<'_, '_> {
    fn size(&self) -> u64 {
        self.size
    }

    fn restart(&mut self) -> io::Result<()> {
        if let Some(error) = &self.error {
            return Err(io::Error::other(error.to_string()));
        }
        if let Some(file) = &mut self.file {
            file.rewind()?;
        }
        self.started = false;
        self.ended = false;
        self.sent = 0;
        Ok(())
    }
}
impl<'a, 'b> Stream<'a, 'b> {
    fn new(path: &'a Path, observer: &'a mut Observer<'b>, name: &'a str, size: u64) -> Self {
        Self {
            path,
            file: None,
            observer,
            filename: name,
            size,
            sent: 0,
            started: false,
            ended: false,
            error: None,
        }
    }

    fn start(&mut self) -> Result<(), Error> {
        self.observer.progress(Progress {
            filename: self.filename,
            sent: 0,
            size: self.size,
            chunk: 0,
        })?;
        self.observer.check()?;
        if self.file.is_none() {
            self.file = Some(File::open(self.path)?);
        }
        self.started = true;
        if self.size == 0 {
            self.check_size()?;
            self.ended = true;
        }
        Ok(())
    }

    fn check_size(&self) -> Result<(), Error> {
        let file = self
            .file
            .as_ref()
            .ok_or_else(|| Error::Source("upload file unavailable".into()))?;
        if file.metadata()?.len() != self.size {
            return Err(Error::Source("upload file size changed".into()));
        }
        Ok(())
    }

    fn read_chunk(&mut self, output: &mut [u8]) -> Result<usize, Error> {
        if self.ended || output.is_empty() {
            return Ok(0);
        }
        if !self.started {
            self.start()?;
        }
        self.observer.check()?;
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| Error::Source("upload file unavailable".into()))?;
        let remaining = usize::try_from(self.size - self.sent).unwrap_or(usize::MAX);
        let size = output.len().min(CHUNK_SIZE).min(remaining);
        if size == 0 {
            self.ended = true;
            return Ok(0);
        }
        if let Err(error) = file.read_exact(&mut output[..size]) {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                return Err(Error::Source("upload file size changed".into()));
            }
            return Err(error.into());
        }
        self.sent +=
            u64::try_from(size).map_err(|_| Error::Source("chunk length overflow".into()))?;
        // A fixed-length sender can finish without one more read for EOF.
        if self.sent == self.size {
            self.check_size()?;
        }
        self.observer.progress(Progress {
            filename: self.filename,
            sent: self.sent,
            size: self.size,
            chunk: size,
        })?;
        Ok(size)
    }
}
impl Read for Stream<'_, '_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        match self.read_chunk(output) {
            Ok(count) => Ok(count),
            Err(error) => {
                let message = error.to_string();
                self.error = Some(error);
                Err(io::Error::other(message))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamed_body_restarts_after_partial_reads_and_eof() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("rlog");
        fs::write(&path, b"abcdef").unwrap();
        let mut updates = Vec::new();
        let mut progress = |event: Progress<'_>| {
            updates.push((event.sent, event.chunk));
            Ok(())
        };
        let mut observer = Observer {
            cancel: None,
            progress: Some(&mut progress),
        };
        let mut stream = Stream::new(&path, &mut observer, "rlog", 6);
        let mut body = Body::Stream(&mut stream);
        assert_eq!(body.read(&mut []).unwrap(), 0);
        let mut prefix = [0; 2];
        body.read_exact(&mut prefix).unwrap();
        assert_eq!(&prefix, b"ab");
        for _ in 0..2 {
            body.restart().unwrap();
            let mut bytes = [0; 6];
            body.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"abcdef");
            assert_eq!(body.read(&mut prefix).unwrap(), 0);
        }
        assert_eq!(updates, [(0, 0), (2, 2), (0, 0), (6, 6), (0, 0), (6, 6)]);
    }

    #[test]
    fn cancellation_is_checked_again_before_replaying_a_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("rlog");
        fs::write(&path, b"abc").unwrap();
        let canceled = std::cell::Cell::new(false);
        let mut cancel = || canceled.get();
        let mut observer = Observer {
            cancel: Some(&mut cancel),
            progress: None,
        };
        let mut stream = Stream::new(&path, &mut observer, "rlog", 3);
        let mut chunk = [0; 3];
        assert_eq!(stream.read(&mut chunk).unwrap(), 3);
        stream.restart().unwrap();
        canceled.set(true);
        assert!(stream.read(&mut chunk).is_err());
        assert!(matches!(stream.error, Some(Error::Canceled)));
        assert_eq!(stream.sent, 0);
    }

    #[test]
    fn source_length_changes_do_not_look_like_completed_uploads() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("rlog");
        fs::write(&path, b"abc").unwrap();
        for size in [2, 4] {
            let mut updates = Vec::new();
            let mut progress = |event: Progress<'_>| {
                updates.push(event.sent);
                Ok(())
            };
            let mut observer = Observer {
                cancel: None,
                progress: Some(&mut progress),
            };
            let mut stream = Stream::new(&path, &mut observer, "rlog", size);
            let mut bytes = Vec::new();
            assert!(stream.read_to_end(&mut bytes).is_err());
            assert!(bytes.len() <= size as usize);
            assert!(stream.restart().is_err());
            assert_eq!(updates, [0]);
        }
    }

    #[test]
    fn retry_budget_and_retry_after_are_bounded() {
        let delays = |status, header: &str| {
            let mut headers = ureq::http::HeaderMap::new();
            headers.insert("retry-after", header.parse().unwrap());
            let response = Ok(crate::Response {
                status,
                headers,
                body: vec![],
            });
            (0..5)
                .filter_map(|n| retry_delay(&response, n).map(|d| d.as_secs()))
                .collect::<Vec<_>>()
        };
        for status in [408, 502, 503, 504] {
            assert_eq!(delays(status, "15"), [2, 5]);
        }
        for status in [200, 400, 401, 403, 404, 413, 500] {
            assert!(delays(status, "15").is_empty());
        }
        for invalid in ["", "-1", "+2", "1.5", "tomorrow"] {
            assert_eq!(delays(429, invalid), [5, 12, 20]);
        }
        for (header, seconds) in [("0", 1), ("9", 9), ("200", 30)] {
            assert_eq!(delays(429, header), [seconds; 3]);
        }
        let broken = Err(Error::Io(io::ErrorKind::BrokenPipe.into()));
        assert_eq!(retry_delay(&broken, 0), Some(Duration::from_secs(2)));
        assert_eq!(retry_delay(&broken, 1), Some(Duration::from_secs(5)));
        assert_eq!(retry_delay(&broken, 2), None);
        for error in [
            Error::Canceled,
            Error::MissingSession,
            Error::InvalidFilename,
            Error::MissingFile("rlog".into()),
            Error::Source("size mismatch".into()),
        ] {
            assert_eq!(retry_delay(&Err(error), 0), None);
        }
    }

    #[test]
    fn cancellation_interrupts_backoff_between_slices() {
        let mut polls = 0;
        let mut cancel = || {
            polls += 1;
            polls == 3
        };
        let mut observer = Observer {
            cancel: Some(&mut cancel),
            progress: None,
        };
        assert!(matches!(
            wait_for_retry(&mut observer, Duration::from_secs(30)),
            Err(Error::Canceled)
        ));
        assert_eq!(polls, 3);
    }
}
