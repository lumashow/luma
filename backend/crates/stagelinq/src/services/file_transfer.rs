//! Replies carry no id of ours, so a connection runs one request at a time. One
//! worker per device owns the connection and takes jobs from a queue, urgent
//! ones first. Waiting on a request longer than one chunk keeps the deck's
//! BeatInfo on time: a larger request delays it by hundreds of milliseconds.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{timeout, Duration};

use crate::protocol::{build_file_request, parse_file_reply, FileReply, FileRequest, FileStat};

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// Larger than any frame the device sends.
const MAX_FRAME: usize = 16 * 1024 * 1024;

/// A file on a device, as a deck's `TrackNetworkPath` names it:
/// `net://<device id>/<source>/Engine Library/Music/song.mp3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkPath {
    pub device: [u8; 16],
    /// The path FileTransfer knows it by.
    pub path: String,
}

impl NetworkPath {
    pub fn parse(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("net://")?;
        let (id, path) = rest.split_once('/')?;
        let hex: Vec<u8> = id.bytes().filter(|byte| *byte != b'-').collect();
        if hex.len() != 32 || path.is_empty() {
            return None;
        }
        let mut device = [0u8; 16];
        for (byte, pair) in device.iter_mut().zip(hex.chunks_exact(2)) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(Self {
            device,
            path: format!("/{path}"),
        })
    }

    /// The Engine library this file is in and its path inside it, as the
    /// library's `Track.path` holds it.
    pub fn in_library(&self) -> Option<(&str, &str)> {
        const FOLDER: &str = "/Engine Library";
        let at = self.path.find("/Engine Library/")?;
        let (library, rest) = self.path.split_at(at + FOLDER.len());
        Some((library, rest.strip_prefix('/')?))
    }
}

type Progress = Box<dyn Fn(u64, u64) + Send + Sync>;

enum Work {
    Stat {
        path: String,
        reply: oneshot::Sender<io::Result<FileStat>>,
    },
    FirstChunk {
        path: String,
        reply: oneshot::Sender<io::Result<Vec<u8>>>,
    },
    Download {
        path: String,
        dest: PathBuf,
        progress: Progress,
        reply: oneshot::Sender<io::Result<u64>>,
    },
}

struct Job {
    urgent: bool,
    work: Work,
}

impl Job {
    fn abandoned(&self) -> bool {
        match &self.work {
            Work::Stat { reply, .. } => reply.is_closed(),
            Work::FirstChunk { reply, .. } => reply.is_closed(),
            Work::Download { reply, .. } => reply.is_closed(),
        }
    }
}

/// Cheap to clone; the worker ends with the last clone.
#[derive(Clone)]
pub struct FileTransfer {
    jobs: mpsc::UnboundedSender<Job>,
}

impl FileTransfer {
    /// `connect` opens the service, and is called again
    /// after a connection fails.
    pub fn spawn<S, C, F>(connect: C) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
        C: FnMut() -> F + Send + 'static,
        F: Future<Output = io::Result<S>> + Send + 'static,
    {
        let (jobs, queue) = mpsc::unbounded_channel();
        tokio::spawn(run(connect, queue));
        Self { jobs }
    }

    pub async fn stat(&self, path: &str) -> io::Result<FileStat> {
        let (reply, answer) = oneshot::channel();
        self.submit(Job {
            urgent: true,
            work: Work::Stat {
                path: path.to_string(),
                reply,
            },
        })?;
        answer.await.map_err(|_| worker_gone())?
    }

    /// The start of `path`, one chunk of it: enough to read a file's header
    /// without copying the file.
    pub async fn first_chunk(&self, path: &str) -> io::Result<Vec<u8>> {
        let (reply, answer) = oneshot::channel();
        self.submit(Job {
            urgent: true,
            work: Work::FirstChunk {
                path: path.to_string(),
                reply,
            },
        })?;
        answer.await.map_err(|_| worker_gone())?
    }

    /// Copy `path` to `dest`, which appears only once the whole file has
    /// arrived. `progress` gets the bytes done and the total. Dropping the
    /// future cancels the transfer.
    pub async fn download(
        &self,
        path: &str,
        dest: &Path,
        urgent: bool,
        progress: impl Fn(u64, u64) + Send + Sync + 'static,
    ) -> io::Result<u64> {
        let (reply, answer) = oneshot::channel();
        self.submit(Job {
            urgent,
            work: Work::Download {
                path: path.to_string(),
                dest: dest.to_path_buf(),
                progress: Box::new(progress),
                reply,
            },
        })?;
        answer.await.map_err(|_| worker_gone())?
    }

    fn submit(&self, job: Job) -> io::Result<()> {
        self.jobs.send(job).map_err(|_| worker_gone())
    }
}

fn worker_gone() -> io::Error {
    io::Error::new(
        io::ErrorKind::BrokenPipe,
        "the device's file service stopped",
    )
}

async fn run<S, C, F>(mut connect: C, mut jobs: mpsc::UnboundedReceiver<Job>)
where
    S: AsyncRead + AsyncWrite + Unpin,
    C: FnMut() -> F,
    F: Future<Output = io::Result<S>>,
{
    let mut queue: VecDeque<Job> = VecDeque::new();
    let mut link: Option<Link<S>> = None;
    loop {
        while let Ok(job) = jobs.try_recv() {
            queue.push_back(job);
        }
        queue.retain(|job| !job.abandoned());
        let next = queue.iter().position(|job| job.urgent).unwrap_or(0);
        let job = match queue.remove(next) {
            Some(job) => job,
            None => match jobs.recv().await {
                Some(job) => job,
                None => return,
            },
        };
        if link.is_none() {
            match connect().await {
                Ok(stream) => link = Some(Link { stream }),
                Err(error) => {
                    job.fail(error);
                    continue;
                }
            }
        }
        let open = link.as_mut().expect("connected above");
        let healthy = match job.work {
            Work::Stat { path, reply } => {
                let result = open.stat(&path).await;
                let healthy = keeps_connection(&result);
                let _ = reply.send(result);
                healthy
            }
            Work::FirstChunk { path, reply } => {
                let result = open.first_chunk(&path).await;
                let healthy = keeps_connection(&result);
                let _ = reply.send(result);
                healthy
            }
            Work::Download {
                path,
                dest,
                progress,
                reply,
            } => {
                let result = open.download(&path, &dest, &progress, &reply).await;
                let healthy = keeps_connection(&result);
                let _ = reply.send(result);
                healthy
            }
        };
        if !healthy {
            link = None;
        }
    }
}

impl Job {
    fn fail(self, error: io::Error) {
        match self.work {
            Work::Stat { reply, .. } => {
                let _ = reply.send(Err(error));
            }
            Work::FirstChunk { reply, .. } => {
                let _ = reply.send(Err(error));
            }
            Work::Download { reply, .. } => {
                let _ = reply.send(Err(error));
            }
        }
    }
}

/// Whether the connection is still in step after `result`: a missing file or
/// a cancelled transfer is an answer, anything else may have left replies
/// unread.
fn keeps_connection<T>(result: &io::Result<T>) -> bool {
    match result {
        Ok(_) => true,
        Err(error) => matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::Interrupted
        ),
    }
}

struct Link<S> {
    stream: S,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link<S> {
    async fn send(&mut self, request: FileRequest<'_>) -> io::Result<()> {
        self.stream.write_all(&build_file_request(request)).await
    }

    async fn reply(&mut self) -> io::Result<FileReply> {
        timeout(REPLY_TIMEOUT, async {
            loop {
                let size = self.stream.read_u32().await? as usize;
                if size > MAX_FRAME {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("FileTransfer frame of {size} bytes"),
                    ));
                }
                let mut frame = vec![0u8; size];
                self.stream.read_exact(&mut frame).await?;
                if let Some(reply) = parse_file_reply(&frame)? {
                    return Ok(reply);
                }
            }
        })
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "the device stopped answering file requests",
            )
        })?
    }

    async fn stat(&mut self, path: &str) -> io::Result<FileStat> {
        self.send(FileRequest::Stat(path)).await?;
        match self.reply().await? {
            FileReply::Stat(stat) if stat.exists => Ok(stat),
            FileReply::Stat(_) => Err(not_found(path)),
            other => Err(unexpected("a stat", &other)),
        }
    }

    async fn first_chunk(&mut self, path: &str) -> io::Result<Vec<u8>> {
        self.send(FileRequest::Open(path)).await?;
        let (size, transfer) = match self.reply().await? {
            FileReply::Opened { size, transfer } => (size, transfer),
            other => return Err(unexpected("an open", &other)),
        };
        if size == 0 {
            self.send(FileRequest::Finish).await?;
            return Err(not_found(path));
        }
        self.send(FileRequest::Read {
            transfer,
            first: 0,
            last: 0,
        })
        .await?;
        let data = match self.reply().await? {
            FileReply::Chunk { offset: 0, data } => data,
            other => return Err(unexpected("a read", &other)),
        };
        self.send(FileRequest::Finish).await?;
        Ok(data)
    }

    async fn download(
        &mut self,
        path: &str,
        dest: &Path,
        progress: &Progress,
        waiting: &oneshot::Sender<io::Result<u64>>,
    ) -> io::Result<u64> {
        self.send(FileRequest::Open(path)).await?;
        let (size, transfer) = match self.reply().await? {
            FileReply::Opened { size, transfer } => (size, transfer),
            other => return Err(unexpected("an open", &other)),
        };
        if size == 0 {
            self.send(FileRequest::Finish).await?;
            return Err(not_found(path));
        }
        let mut part = dest.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        let copied = self
            .copy(&part, transfer, size, progress, waiting)
            .await
            .map(|()| size);
        // Asked for whatever happened, unless the connection itself is what
        // failed, in which case it is dropped with the transfer.
        if keeps_connection(&copied) {
            self.send(FileRequest::Finish).await?;
        }
        match copied {
            Ok(size) => {
                tokio::fs::rename(&part, dest).await?;
                Ok(size)
            }
            Err(error) => {
                let _ = tokio::fs::remove_file(&part).await;
                Err(error)
            }
        }
    }

    async fn copy(
        &mut self,
        part: &Path,
        transfer: u32,
        size: u64,
        progress: &Progress,
        waiting: &oneshot::Sender<io::Result<u64>>,
    ) -> io::Result<()> {
        if let Some(parent) = part.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut file = tokio::fs::File::create(part).await?;
        let mut done = 0u64;
        let mut chunk = 0u64;
        while done < size {
            if waiting.is_closed() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "transfer cancelled",
                ));
            }
            self.send(FileRequest::Read {
                transfer,
                first: chunk,
                last: chunk,
            })
            .await?;
            let (offset, data) = match self.reply().await? {
                FileReply::Chunk { offset, data } => (offset, data),
                other => return Err(unexpected("a read", &other)),
            };
            if offset != done || data.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("expected a chunk at {done}, got {} at {offset}", data.len()),
                ));
            }
            let take = data.len().min((size - done) as usize);
            file.write_all(&data[..take]).await?;
            done += take as u64;
            chunk += 1;
            progress(done, size);
        }
        file.flush().await
    }
}

fn not_found(path: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{path} is not on the device"),
    )
}

fn unexpected(asked: &str, reply: &FileReply) -> io::Error {
    let got = match reply {
        FileReply::Stat(_) => "a stat",
        FileReply::Opened { .. } => "an open",
        FileReply::Chunk { .. } => "a chunk",
        FileReply::Refused => "a refusal",
    };
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the device answered {asked} with {got}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::{duplex, DuplexStream};

    const CHUNK: usize = 1024;

    fn temp(name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "stagelinq-files-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn song(len: usize) -> Vec<u8> {
        (0..len).map(|at| (at % 251) as u8).collect()
    }

    #[derive(Clone)]
    struct Device {
        file: Vec<u8>,
        /// Hang up instead of answering this read.
        drop_at_chunk: Option<u64>,
        ops: Arc<Mutex<Vec<u32>>>,
    }

    impl Device {
        fn new(file: Vec<u8>) -> Self {
            Self {
                file,
                drop_at_chunk: None,
                ops: Arc::default(),
            }
        }

        fn connect(&self) -> impl FnMut() -> std::future::Ready<io::Result<DuplexStream>> {
            let device = self.clone();
            move || {
                let (ours, theirs) = duplex(256 * 1024);
                tokio::spawn(device.clone().serve(theirs));
                std::future::ready(Ok(ours))
            }
        }

        async fn serve(self, mut stream: DuplexStream) {
            // The device's own request, which the client has to skip.
            let _ = stream.write_all(&frame(3, 0x7d2, &[0; 4])).await;
            loop {
                let Ok(size) = stream.read_u32().await else {
                    return;
                };
                let mut request = vec![0u8; size as usize];
                if stream.read_exact(&mut request).await.is_err() {
                    return;
                }
                let op = u32::from_be_bytes(request[8..12].try_into().unwrap());
                self.ops.lock().unwrap().push(op);
                let reply = match op {
                    0x7d1 => {
                        let mut body = vec![0u8; 53];
                        body[0] = u8::from(!self.file.is_empty());
                        body[19..27].copy_from_slice(&7u64.to_be_bytes());
                        body[45..].copy_from_slice(&(self.file.len() as u64).to_be_bytes());
                        frame(0, 1, &body)
                    }
                    0x7d4 => {
                        let mut body = (self.file.len() as u64).to_be_bytes().to_vec();
                        body.extend_from_slice(&5u32.to_be_bytes());
                        frame(0, 4, &body)
                    }
                    0x7d5 => {
                        let index = u64::from_be_bytes(request[20..28].try_into().unwrap());
                        if self.drop_at_chunk == Some(index) {
                            return;
                        }
                        let start = index as usize * CHUNK;
                        let end = (start + CHUNK).min(self.file.len());
                        let mut body = (start as u64).to_be_bytes().to_vec();
                        body.extend_from_slice(&((end - start) as u32).to_be_bytes());
                        body.extend_from_slice(&self.file[start..end]);
                        frame(0, 5, &body)
                    }
                    _ => continue,
                };
                if stream.write_all(&reply).await.is_err() {
                    return;
                }
            }
        }
    }

    fn frame(request: u32, op: u32, body: &[u8]) -> Vec<u8> {
        let mut out = ((12 + body.len()) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(b"fltx");
        out.extend_from_slice(&request.to_be_bytes());
        out.extend_from_slice(&op.to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn a_track_network_path_names_its_device_file_and_library() {
        let parsed = NetworkPath::parse(
            "net://553703ec-9cc2-4695-956f-da692cf17428/DJ (USB 1)/Engine Library/Music/a b.mp3",
        )
        .unwrap();
        assert_eq!(parsed.device[0], 0x55);
        assert_eq!(parsed.device[15], 0x28);
        assert_eq!(parsed.path, "/DJ (USB 1)/Engine Library/Music/a b.mp3");
        assert_eq!(
            parsed.in_library(),
            Some(("/DJ (USB 1)/Engine Library", "Music/a b.mp3"))
        );
        assert_eq!(NetworkPath::parse("/local/file.mp3"), None);
        assert_eq!(NetworkPath::parse("net://not-a-token/file.mp3"), None);
    }

    #[tokio::test]
    async fn a_file_arrives_whole_whatever_the_chunk_boundaries() {
        for len in [1, CHUNK - 1, CHUNK, CHUNK + 1, CHUNK * 5 + 17] {
            let file = song(len);
            let files = FileTransfer::spawn(Device::new(file.clone()).connect());
            let dest = temp("song.mp3");
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = seen.clone();
            let size = files
                .download("/DJ/song.mp3", &dest, true, move |done, total| {
                    log.lock().unwrap().push((done, total));
                })
                .await
                .unwrap();
            assert_eq!(size, len as u64);
            assert_eq!(std::fs::read(&dest).unwrap(), file);
            let seen = seen.lock().unwrap();
            assert!(seen.windows(2).all(|pair| pair[0].0 < pair[1].0));
            assert_eq!(seen.last(), Some(&(len as u64, len as u64)));
        }
    }

    #[tokio::test]
    async fn a_stat_reads_the_size_and_a_missing_file_says_so() {
        let files = FileTransfer::spawn(Device::new(song(4096)).connect());
        assert_eq!(files.stat("/DJ/song.mp3").await.unwrap().size, 4096);
        let missing = FileTransfer::spawn(Device::new(Vec::new()).connect());
        assert_eq!(
            missing.stat("/DJ/gone.mp3").await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[tokio::test]
    async fn the_first_chunk_is_read_without_copying_the_file() {
        let file = song(CHUNK * 3);
        let device = Device::new(file.clone());
        let ops = device.ops.clone();
        let files = FileTransfer::spawn(device.connect());
        assert_eq!(files.first_chunk("/m.db").await.unwrap(), file[..CHUNK]);
        assert_eq!(files.first_chunk("/m.db").await.unwrap(), file[..CHUNK]);
        let ops = ops.lock().unwrap();
        assert_eq!(ops.iter().filter(|op| **op == 0x7d5).count(), 2);
        assert_eq!(ops.iter().filter(|op| **op == 0x7d6).count(), 2);
    }

    #[tokio::test]
    async fn a_lost_connection_leaves_no_file_and_the_next_job_reconnects() {
        let file = song(CHUNK * 3);
        let mut device = Device::new(file.clone());
        device.drop_at_chunk = Some(1);
        let files = FileTransfer::spawn(device.connect());
        let dest = temp("song.mp3");
        assert!(files.download("/s", &dest, true, |_, _| ()).await.is_err());
        assert!(!dest.exists());
        assert!(std::fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .next()
            .is_none());
        assert_eq!(
            files.stat("/s").await.unwrap().size,
            file.len() as u64,
            "the worker opens a new connection"
        );
    }

    #[tokio::test]
    async fn dropping_a_download_cancels_it_and_finishes_the_transfer() {
        let device = Device::new(song(CHUNK * 64));
        let ops = device.ops.clone();
        let files = FileTransfer::spawn(device.connect());
        let dest = temp("song.mp3");
        let (started, wait) = oneshot::channel();
        let started = Mutex::new(Some(started));
        let transfer = files.download("/s", &dest, true, move |_, _| {
            if let Some(started) = started.lock().unwrap().take() {
                let _ = started.send(());
            }
        });
        tokio::select! {
            _ = transfer => panic!("the transfer should still be running"),
            _ = wait => {}
        }
        assert_eq!(files.stat("/s").await.unwrap().size, (CHUNK * 64) as u64);
        let ops = ops.lock().unwrap();
        assert!(ops.contains(&0x7d6));
        let reads = ops.iter().filter(|op| **op == 0x7d5).count();
        assert!(reads < 64, "only {reads} of 64 chunks should be read");
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn an_urgent_job_goes_ahead_of_queued_ones() {
        let device = Device::new(song(CHUNK));
        let ops = device.ops.clone();
        let files = FileTransfer::spawn(device.connect());
        let (a, b) = (temp("a"), temp("b"));
        let (first, second, stat) = tokio::join!(
            files.download("/a", &a, false, |_, _| ()),
            files.download("/b", &b, false, |_, _| ()),
            files.stat("/s"),
        );
        first.unwrap();
        second.unwrap();
        stat.unwrap();
        let ops = ops.lock().unwrap();
        assert_eq!(ops[0], 0x7d1, "the stat was queued last and ran first");
        assert_eq!(ops.iter().filter(|op| **op == 0x7d4).count(), 2);
    }
}
