//! One private parent pipe. No network, configuration, clipboard or credentials.
mod image;
#[cfg(any(target_os = "linux", windows))]
#[allow(unsafe_code)]
mod limits;

use anyhow::{Result, ensure};
use sc_ipc::{IpcFrame, IpcResponse, Task, WorkerJob, read_frame, write_frame};
use std::{
    fs::File,
    io::{self, Read, Write},
    sync::mpsc,
    time::Duration,
};

const MIB: usize = 1024 * 1024;

fn sanitize(file: File, output: &std::path::Path) -> Result<()> {
    let mut html = String::new();
    file.take(256 * 1024 + 1).read_to_string(&mut html)?;
    ensure!(html.len() <= 256 * 1024, "HTML too large");
    let clean = ammonia::Builder::new()
        .tags(
            [
                "p",
                "br",
                "b",
                "i",
                "em",
                "strong",
                "u",
                "s",
                "code",
                "pre",
                "blockquote",
                "ul",
                "ol",
                "li",
                "a",
                "span",
                "div",
            ]
            .into(),
        )
        .add_clean_content_tags(["iframe", "svg", "math", "template"])
        .generic_attributes(Default::default())
        .tag_attributes([("a", ["href"].into())].into())
        .url_relative(ammonia::UrlRelative::Deny)
        .url_schemes(["http", "https", "mailto"].into())
        .attribute_filter(|_, _, value| {
            let lower = value.to_ascii_lowercase();
            (["https://", "http://", "mailto:"]
                .iter()
                .any(|prefix| lower.starts_with(prefix))
                && !value.contains('\\')
                && !value.chars().any(char::is_control))
            .then_some(value.into())
        })
        .clean(&html)
        .to_string();
    File::create_new(output)?.write_all(clean.as_bytes())?;
    Ok(())
}

fn execute(job: WorkerJob) -> Result<bool> {
    let file = File::open(job.input)?;
    ensure!(file.metadata()?.is_file(), "expected file");
    match job.task {
        Task::SanitizeHtml => {
            sanitize(file, &job.output)?;
            Ok(false)
        }
        Task::TranscodeImage(source) | Task::GenerateThumbnail(source) => {
            let thumb = matches!(job.task, Task::GenerateThumbnail(_));
            image::convert(file, source, &job.output, thumb)
        }
    }
}

fn main() -> Result<()> {
    #[cfg(any(target_os = "linux", windows))]
    limits::install()?;
    let (tx, rx) = mpsc::sync_channel(0);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Ok(IpcFrame::Work(job)) = read_frame(&mut input) {
            if tx.send(job).is_err() {
                break;
            }
        }
    });
    let mut output = io::stdout().lock();
    // scd closes the pipe after four idle seconds. This is the orphan fallback.
    let idle = std::env::var("SC_WORKER_IDLE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(15));
    while let Ok(job) = rx.recv_timeout(idle) {
        let reply = match execute(job) {
            Ok(retire) => IpcResponse::WorkerDone { retire },
            Err(e) => IpcResponse::Error(e.to_string()),
        };
        let done = matches!(reply, IpcResponse::WorkerDone { retire: true });
        write_frame(&mut output, &IpcFrame::Response(reply))?;
        output.flush()?;
        if done {
            break;
        }
    }
    Ok(())
}
