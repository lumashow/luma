//! What can be said about a failure without quoting it. An error's text names
//! files, songs and home directories, so it never leaves the machine; what
//! leaves is which of a fixed list of reasons it is, the numbers the system
//! gives a failure (an OS error, an HTTP status), and for Python the
//! exception's class and the line of the package that raised it.

use super::Device;

/// Pip ends on these words when it cannot reach its index as well as when
/// there is no build for this machine, so it is the answer only when nothing
/// else in the report is.
const NO_WHEEL: &[&str] = &[
    "no matching distribution",
    "could not find a version that satisfies",
];

/// Each reason and what its errors say, in lower case. The first match wins,
/// so a cause comes before the symptoms it also prints.
const REASONS: &[(&str, &[&str])] = &[
    (
        "disk_full",
        &[
            "no space left",
            "not enough space",
            "disk full",
            "database or disk is full",
            "os error 28)",
            "os error 112)",
        ],
    ),
    (
        "gpu_out_of_memory",
        &["cuda out of memory", "mps backend out of memory"],
    ),
    (
        "out_of_memory",
        &[
            "memoryerror",
            "out of memory",
            "cannot allocate memory",
            "can't allocate memory",
            "signal: 9",
            // Windows has no room left to commit, so it cannot even map a
            // library: torch's own fail to load.
            "paging file is too small",
            "winerror 1455",
            "os error 1455)",
        ],
    ),
    (
        "unsupported_cpu",
        &["signal: 4", "0xc000001d", "illegal instruction"],
    ),
    (
        "native_crash",
        &[
            "signal: 11",
            "signal: 10",
            "signal: 6",
            "signal: 5",
            "0xc0000005",
            "0xc0000409",
            "segmentation fault",
        ],
    ),
    (
        "native_library",
        &[
            "dll load failed",
            "winerror 126",
            "winerror 127",
            "winerror 1114",
            "cannot open shared object",
            "library not loaded",
            "symbol not found",
            "undefined symbol",
            "glibc",
        ],
    ),
    (
        "missing_module",
        &["modulenotfounderror", "no module named", "importerror"],
    ),
    (
        "gpu",
        &[
            "cuda error",
            "not compiled with cuda",
            "no kernel image",
            "cudnn",
            "mps backend",
            "for the mps device",
            "device lost",
        ],
    ),
    (
        "dependency_conflict",
        &["resolutionimpossible", "conflicting dependencies"],
    ),
    (
        "checksum",
        &["hash mismatch", "do not match the hashes", "checksum"],
    ),
    (
        "certificate",
        &["certificate_verify_failed", "certificate verify failed"],
    ),
    ("proxy", &["proxyerror", "cannot connect to proxy"]),
    (
        "rate_limited",
        &["http error 429", "429 client error", "too many requests"],
    ),
    (
        "download_refused",
        &[
            "http error 4",
            "http error 5",
            " client error",
            " server error",
        ],
    ),
    // After a refusal, which is why nothing came; before what a connection
    // says when it breaks part way through the file.
    ("download_unfinished", &["did not finish downloading"]),
    (
        "offline",
        &[
            "could not reach",
            "failed to establish a new connection",
            "connectionerror",
            "name or service not known",
            "nodename nor servname",
            "temporary failure in name resolution",
            "getaddrinfo",
            "dns error",
            "network is unreachable",
            "error sending request",
            "connection refused",
            "connection reset",
        ],
    ),
    ("timeout", &["timed out", "timeout"]),
    (
        "permission",
        &[
            "permission denied",
            "permissionerror",
            "access is denied",
            "operation not permitted",
            "read-only file system",
        ],
    ),
    (
        "bundled_python_missing",
        &["unable to locate supported python"],
    ),
    (
        "python_missing",
        &["no managed python environment", "python setup failed"],
    ),
    ("ffmpeg_missing", &["ffmpeg not found", "no ffmpeg"]),
    (
        "unreadable_audio",
        &[
            "invalid data found",
            "could not decode",
            "failed to decode",
            "error opening input",
            "libsndfileerror",
            "nobackenderror",
            "unsupported format",
        ],
    ),
    ("database_busy", &["database is locked", "pool timed out"]),
    ("database", &["sqlite", "no such table", "no such column"]),
    (
        "missing_file",
        &["filenotfounderror", "no such file", "does not exist"],
    ),
    (
        "bad_answer",
        &["failed to parse", "not valid utf-8", "unexpected shape"],
    ),
    (
        "silent_exit",
        &["exited unsuccessfully", "reported no stems"],
    ),
    ("signed_out", &["not signed in", "sign in"]),
];

/// The numbers a failure carries and the words before them, in lower case. They
/// read the same in every language, where the words around them do not: a
/// Japanese Windows says "os error 5" after a sentence no list has.
const CODES: &[(&str, &[&str])] = &[
    ("os_error", &["(os error ", "[winerror "]),
    ("errno", &["[errno "]),
    (
        "http_status",
        &[
            "http error ",
            "http status client error (",
            "http status server error (",
            "returned http ",
            ": http ",
            "returned ",
            "\"httpstatuscode\":",
        ],
    ),
    ("sqlite_code", &["(code: "]),
    ("exit_code", &["(exit code: ", "(exit status: "]),
    ("signal", &["(signal: "]),
];

/// The exceptions an agent's own code is reported by: Python's, then those of
/// `luma_exec`. Its code may define a class named after anything, so only
/// these names are taken.
const CELL_EXCEPTIONS: &[&str] = &[
    "ArithmeticError",
    "AssertionError",
    "AttributeError",
    "FileNotFoundError",
    "ImportError",
    "IndentationError",
    "IndexError",
    "KeyError",
    "KeyboardInterrupt",
    "MemoryError",
    "ModuleNotFoundError",
    "NameError",
    "NotImplementedError",
    "OSError",
    "PermissionError",
    "RecursionError",
    "RuntimeError",
    "StopIteration",
    "SyntaxError",
    "TimeoutError",
    "TypeError",
    "UnboundLocalError",
    "ValueError",
    "ZeroDivisionError",
    "ClipError",
    "LumaBindingError",
    "LumaHostCallError",
    "LumaUnavailableError",
    "PerformHostUnavailableError",
    "PerformRefused",
    "TrackClosedError",
    "TrackError",
    "TrackHostUnavailableError",
    "TrackReadOnlyError",
    "VenueHostUnavailableError",
    "VenueRefused",
];

/// A failure, as far as it may be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// One of [`REASONS`]; else the name of the first of `codes`, else
    /// `other`.
    pub reason: &'static str,
    /// Each of [`CODES`] the error gives.
    pub codes: Vec<(&'static str, u32)>,
    /// The Python exception's class.
    pub exception: Option<Device>,
    /// Where it was raised: a path inside the package or the worker script.
    pub raised_at: Option<(Device, u32)>,
}

impl Failure {
    /// Read `error`, the whole of it: a worker's traceback and pip's output
    /// come after the first line.
    #[must_use]
    pub fn read(error: &str) -> Self {
        let codes = codes(error);
        Self {
            reason: reason(error)
                .or_else(|| codes.first().map(|(code, _)| *code))
                .unwrap_or("other"),
            codes,
            exception: exception(error).map(Device::new),
            raised_at: raised_at(error),
        }
    }
}

/// The exception a cell of the agent's ended on, by a name Python or Luma
/// gives it.
#[must_use]
pub fn cell_exception(traceback: &str) -> &'static str {
    exception(traceback)
        .and_then(|name| CELL_EXCEPTIONS.iter().find(|known| **known == name))
        .copied()
        .unwrap_or("other")
}

/// What an error says first and last is what went wrong; the log between may
/// mention anything, so it is asked only when they say nothing known.
fn reason(error: &str) -> Option<&'static str> {
    let headline = error.lines().next().unwrap_or_default();
    let last = error
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    let error = error.to_lowercase();
    let says = |text: &str, words: &[&str]| words.iter().any(|said| text.contains(said));
    [headline.to_lowercase(), last.to_lowercase(), error.clone()]
        .iter()
        .find_map(|text| REASONS.iter().find(|(_, words)| says(text, words)))
        .map(|(reason, _)| *reason)
        .or_else(|| says(&error, NO_WHEEL).then_some("no_wheel"))
}

/// The last of each code: a chain of errors ends on its cause, and a report on
/// what it died of.
fn codes(error: &str) -> Vec<(&'static str, u32)> {
    let error = error.to_lowercase();
    CODES
        .iter()
        .filter_map(|(code, words)| {
            let value = words
                .iter()
                .flat_map(|said| error.rmatch_indices(said))
                .filter_map(|(at, said)| Some((at, number(&error[at + said.len()..])?)))
                .filter(|(_, value)| *code != "http_status" || (100..600).contains(value))
                .max_by_key(|(at, _)| *at)?
                .1;
            Some((*code, value))
        })
        .collect()
}

/// The number `text` starts with, decimal or `0x` hexadecimal. A negative one
/// is a Windows exception code printed as signed.
fn number(text: &str) -> Option<u32> {
    if let Some(hex) = text.strip_prefix("0x") {
        let end = hex
            .find(|c: char| !c.is_ascii_hexdigit())
            .unwrap_or(hex.len());
        return u32::from_str_radix(&hex[..end], 16).ok();
    }
    let digits = text.strip_prefix('-').unwrap_or(text);
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    if digits.len() == text.len() {
        digits[..end].parse().ok()
    } else {
        Some(format!("-{}", &digits[..end]).parse::<i32>().ok()? as u32)
    }
}

/// The class of the last exception a Python report names, without its module.
fn exception(report: &str) -> Option<&str> {
    report.lines().rev().find_map(|line| {
        let name = line.split(':').next()?.trim();
        let class = name.rsplit('.').next()?;
        let named = name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        let raised = ["Error", "Exception", "Interrupt", "Refused"]
            .iter()
            .any(|end| class.ends_with(end));
        (named && raised).then_some(class)
    })
}

/// The innermost frame of the last traceback in `report`. The directories
/// above a package say where someone keeps their files, so they are cut.
fn raised_at(report: &str) -> Option<(Device, u32)> {
    report.lines().rev().find_map(|line| {
        let (path, rest) = line
            .trim()
            .strip_prefix("File \"")?
            .split_once("\", line ")?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let path = path.replace('\\', "/");
        let inside = path.rsplit_once("/site-packages/").map_or_else(
            || path.rsplit('/').next().unwrap_or_default(),
            |(_, inside)| inside,
        );
        Some((Device::new(inside), digits.parse().ok()?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a worker that ran out of GPU memory leaves in the failure record.
    const TORCH: &str = "Stem worker failed: CUDA out of memory. Tried to allocate 2.50 GiB\n\n\
        Traceback (most recent call last):\n  \
          File \"/Users/julian/Library/Caches/luma/audio_preprocessor.py\", line 88, in main\n  \
          File \"/Users/julian/Library/Caches/luma/python-env/lib/python3.12/site-packages/torch/nn/modules/conv.py\", line 375, in _conv_forward\n\
        torch.OutOfMemoryError: CUDA out of memory. Tried to allocate 2.50 GiB\n\
        {\"error\": \"CUDA out of memory. Tried to allocate 2.50 GiB\"}";

    #[test]
    fn a_torch_failure_is_told_by_reason_class_and_line() {
        let failure = Failure::read(TORCH);
        assert_eq!(failure.reason, "gpu_out_of_memory");
        assert_eq!(failure.exception, Some(Device::new("OutOfMemoryError")));
        assert_eq!(
            failure.raised_at,
            Some((Device::new("torch/nn/modules/conv.py"), 375))
        );
    }

    #[test]
    fn a_path_outside_a_package_keeps_only_its_file() {
        let at = |path: &str| {
            raised_at(&format!("  File \"{path}\", line 7, in main"))
                .unwrap()
                .0
        };
        assert_eq!(
            at("/home/someone/secret/beat_worker.py").as_str(),
            "beat_worker.py"
        );
        assert_eq!(
            at("C:\\Users\\Some One\\env\\Lib\\site-packages\\demucs\\apply.py").as_str(),
            "demucs/apply.py"
        );
    }

    #[test]
    fn errors_are_sorted_by_their_cause() {
        for (error, expected) in [
            (
                "Command to install PyTorch failed.\nstdout: Collecting torch\nstderr: ERROR: Could not install packages due to an OSError: [Errno 28] No space left on device\n",
                "disk_full",
            ),
            (
                "Command to install PyTorch failed.\nstdout: \nstderr: WARNING: Retrying after connection broken by 'NewConnectionError(': Failed to establish a new connection')'\nERROR: Could not find a version that satisfies the requirement torch\n",
                "offline",
            ),
            (
                "Command to install PyTorch failed.\nstdout: \nstderr: ERROR: No matching distribution found for torch==2.6.0\n",
                "no_wheel",
            ),
            (
                "MERT worker failed: OSError: [WinError 126] The specified module could not be found. Error loading \"C:\\x\\torch\\lib\\fbgemm.dll\"",
                "native_library",
            ),
            (
                "Python worker (signal: 9 (SIGKILL)) exited unsuccessfully",
                "out_of_memory",
            ),
            (
                "Python worker failed: [WinError 1455] The paging file is too small for this operation to complete. Error loading \"C:\\x\\torch\\lib\\cudnn_cnn_infer64_8.dll\" or one of its dependencies.",
                "out_of_memory",
            ),
            (
                "Python worker failed: Unable to allocate 1.2 GiB for an array with shape (1025, 160000) and data type complex64\n\nnumpy.core._exceptions._ArrayMemoryError: Unable to allocate 1.2 GiB",
                "out_of_memory",
            ),
            (
                "Stem worker (exit code: 0xc000001d) exited unsuccessfully",
                "unsupported_cpu",
            ),
            (
                "Python worker failed: The beat model did not finish downloading: the connection closed early",
                "download_unfinished",
            ),
            (
                "Stem worker (exit status: 1) failed: The stem model did not finish downloading: the file is damaged",
                "download_unfinished",
            ),
            (
                "Python worker failed: The beat model did not finish downloading: [Errno 54] Connection reset by peer",
                "download_unfinished",
            ),
            (
                "Python worker failed: The beat model did not finish downloading: HTTP Error 404: Not Found",
                "download_refused",
            ),
            (
                "Python worker failed: The beat model did not finish downloading: [Errno 28] No space left on device",
                "disk_full",
            ),
            (
                "sign_in: Could not reach Supabase: this library is offline",
                "offline",
            ),
            (
                "Failed to write python worker C:\\Users\\x\\model_download.py: アクセスが拒否されました。 (os error 5)",
                "os_error",
            ),
            ("something nobody has seen", "other"),
            ("", "other"),
        ] {
            assert_eq!(Failure::read(error).reason, expected, "{error}");
        }
    }

    #[test]
    fn the_numbers_of_a_failure_are_told_in_any_language() {
        for (error, expected) in [
            (
                "could not bind port 6454: Обычно разрешается только одно использование (os error 10048)",
                vec![("os_error", 10048)],
            ),
            (
                "OSError: [WinError 10106] Der angeforderte Dienstanbieter konnte nicht geladen werden",
                vec![("os_error", 10106)],
            ),
            (
                "PermissionError: [Errno 13] Permission denied: '/home/someone/Halcyon Hall.mp3'",
                vec![("errno", 13)],
            ),
            (
                "error returned from database: (code: 14) unable to open database file",
                vec![("sqlite_code", 14)],
            ),
            (
                "HTTP status client error (403 Forbidden) for url (https://example.com/7)",
                vec![("http_status", 403)],
            ),
            ("OpenRouter returned 429: slow down", vec![("http_status", 429)]),
            (
                "MERT worker (exit code: 0xc0000005) failed",
                vec![("exit_code", 0xc000_0005)],
            ),
            ("the search returned 12 songs from 2024", vec![]),
            ("track 404 is missing", vec![]),
        ] {
            assert_eq!(codes(error), expected, "{error}");
        }
    }

    #[test]
    fn a_cells_own_exception_class_is_not_named() {
        assert_eq!(
            cell_exception("Traceback…\nKeyError: 'front_wash'"),
            "KeyError"
        );
        assert_eq!(
            cell_exception("Traceback…\nluma_exec.host_errors.VenueRefused: no Halcyon Hall"),
            "VenueRefused"
        );
        assert_eq!(
            cell_exception("Traceback…\nHalcyonHallError: no rig"),
            "other"
        );
        assert_eq!(cell_exception(""), "other");
    }
}
