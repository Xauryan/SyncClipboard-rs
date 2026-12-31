use anyhow::{Context, Result};
use sc_ipc::{
    ImageSource as Source, IpcFrame, IpcResponse, Task, WorkerJob, read_frame, write_frame,
};
use std::{
    fs,
    io::{BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Worker(Child);

impl Worker {
    fn start() -> Result<Self> {
        Self::with_idle(15_000)
    }
    fn with_idle(ms: u64) -> Result<Self> {
        Ok(Self(
            Command::new(env!("CARGO_BIN_EXE_sc-worker"))
                .env_clear()
                .env("SC_WORKER_IDLE_MS", ms.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?,
        ))
    }
    fn job(&mut self, task: Task, input: &Path, output: &Path) -> Result<IpcResponse> {
        let stdin = self.0.stdin.as_mut().context("stdin")?;
        write_frame(
            stdin,
            &IpcFrame::Work(WorkerJob {
                task,
                input: input.to_owned(),
                output: output.to_owned(),
            }),
        )?;
        stdin.flush()?;
        let IpcFrame::Response(reply) = read_frame(self.0.stdout.as_mut().context("stdout")?)?
        else {
            anyhow::bail!("missing reply")
        };
        Ok(reply)
    }

    fn exited(&mut self, max: Duration) -> Result<Duration> {
        let start = Instant::now();
        while self.0.try_wait()?.is_none() {
            anyhow::ensure!(start.elapsed() < max, "worker still running");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(self.0.wait()?.success());
        Ok(start.elapsed())
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn pixels_thumbnail_bomb_and_html() -> Result<()> {
    let mut worker = Worker::start()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let input = dir.join("rgba");
    let png = dir.join("encoded.png");
    let thumb = dir.join("thumbnail.png");
    let mut file = fs::File::create(&input)?;
    for _ in 0..2160 {
        file.write_all(&[0, 123, 254, 255].repeat(3840))?;
    }
    drop(file);
    let ok = IpcResponse::WorkerDone { retire: false };
    assert_eq!(
        worker.job(
            Task::TranscodeImage(Source::Rgba {
                width: 3840,
                height: 2160
            }),
            &input,
            &png
        )?,
        ok
    );
    assert_eq!(
        worker.job(Task::GenerateThumbnail(Source::Png), &png, &thumb)?,
        ok
    );
    let mut reader = png::Decoder::new(BufReader::new(fs::File::open(&thumb)?)).read_info()?;
    let mut rgba = vec![0; 320 * 180 * 4];
    let output = reader.next_frame(&mut rgba)?;
    assert_eq!((output.width, output.height), (320, 180));
    assert_eq!(&rgba[..4], &[0, 123, 254, 255]);

    let mut bomb = fs::read(&png)?;
    bomb[16..20].copy_from_slice(&100_000u32.to_be_bytes());
    bomb[20..24].copy_from_slice(&100_000u32.to_be_bytes());
    fs::write(&input, &bomb[..33])?;
    let reject = dir.join("bomb");
    assert!(
        matches!(worker.job(Task::TranscodeImage(Source::Png),&input,&reject)?,IpcResponse::Error(e) if e.contains("dimensions"))
    );
    assert!(!reject.exists());

    let html = dir.join("clean");
    fs::write(
        &input,
        r#"<div onclick="run()" background="\\evil\smb"><script>evil()</script><style>evil</style><iframe>evil</iframe><svg><text>evil</text></svg>
      <img src="https://evil/pixel" onerror="bad()"><img src="\\evil\smb"><p style="background:url(https://evil)">正文</p>
      <a href="javascript:bad()">unsafe</a><a href="//evil">relative</a><a href="\\evil\smb">unc</a>
      <a href="https://example.org">ok</a><a href="mailto:a@example.org">mail</a></div>"#,
    )?;
    assert_eq!(worker.job(Task::SanitizeHtml, &input, &html)?, ok);
    let result = fs::read_to_string(html)?;
    for removed in [
        "evil",
        "onerror",
        "onclick",
        "javascript:",
        "background",
        "src=",
        "<img",
        "<svg",
        "<script",
        "<style",
        "<iframe",
    ] {
        assert!(!result.contains(removed), "{result}");
    }
    for kept in ["正文", "https://example.org", "mailto:a@example.org"] {
        assert!(result.contains(kept), "{result}");
    }
    Ok(())
}

#[test]
fn idle_shutdown_with_stdin_still_open() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input");
    fs::write(&input, "idle")?;
    let mut worker = Worker::with_idle(300)?;
    let start = Instant::now();
    assert_eq!(
        worker.job(Task::SanitizeHtml, &input, &dir.path().join("out"))?,
        IpcResponse::WorkerDone { retire: false }
    );
    worker.exited(Duration::from_secs(3))?;
    assert!(start.elapsed() >= Duration::from_millis(300));
    Ok(())
}

#[test]
fn bitmap_and_dib_convert_bgr_and_padding() -> Result<()> {
    let mut worker = Worker::start()?;
    let dir = tempfile::tempdir()?;
    for source in [Source::Bmp, Source::Dib] {
        let mut bmp = vec![0u8; 58];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[10] = 54;
        bmp[14] = 40;
        bmp[18] = 1;
        bmp[22] = 1;
        bmp[26] = 1;
        bmp[28] = 24;
        bmp[54..].copy_from_slice(&[7, 17, 31, 0]);
        let input = dir.path().join("input");
        let out = dir.path().join(format!("{source:?}.png"));
        fs::write(
            &input,
            if source == Source::Dib {
                &bmp[14..]
            } else {
                &bmp
            },
        )?;
        assert_eq!(
            worker.job(Task::TranscodeImage(source), &input, &out)?,
            IpcResponse::WorkerDone { retire: false }
        );
        let mut reader = png::Decoder::new(BufReader::new(fs::File::open(out)?)).read_info()?;
        let mut pixel = [0; 4];
        reader.next_frame(&mut pixel)?;
        assert_eq!(pixel, [31, 17, 7, 255]);
    }
    Ok(())
}

#[test]
fn high_water_job_retires_immediately() -> Result<()> {
    let mut worker = Worker::start()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("large");
    fs::File::create(&path)?.set_len(4096 * 4097 * 4)?;
    assert_eq!(
        worker.job(
            Task::TranscodeImage(Source::Rgba {
                width: 4096,
                height: 4097
            }),
            &path,
            &dir.path().join("large.png")
        )?,
        IpcResponse::WorkerDone { retire: true }
    );
    worker.exited(Duration::from_secs(2))?;
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn inherited_hard_limit_below_256_mib_allows_startup() -> Result<()> {
    let result = Command::new("/bin/sh")
        .env_clear()
        .args([
            "-c",
            r#"ulimit -v 131072 && exec "$1""#,
            "test",
            env!("CARGO_BIN_EXE_sc-worker"),
        ])
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

#[test]
fn jpeg_with_large_exif_and_display_p3_profile_decodes() -> Result<()> {
    let mut worker = Worker::start()?;
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("phone.jpg");
    let jpeg = include_bytes!("../../../tests/exif-p3.jpg");
    assert_eq!(&jpeg[..4], b"\xff\xd8\xff\xe1");
    let app2 = 4 + u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize;
    assert!(app2 > 8192);
    assert_eq!(&jpeg[app2..app2 + 2], b"\xff\xe2");
    assert!(jpeg[app2 + 4..].starts_with(b"ICC_PROFILE\0"));
    fs::write(&input, jpeg)?;
    let output = dir.path().join("thumb.png");
    assert_eq!(
        worker.job(Task::GenerateThumbnail(Source::Jpeg), &input, &output)?,
        IpcResponse::WorkerDone { retire: false }
    );
    let mut reader = png::Decoder::new(BufReader::new(fs::File::open(output)?)).read_info()?;
    let frame = reader.next_frame(&mut vec![0; 320 * 180 * 4])?;
    assert_eq!((frame.width, frame.height), (320, 180));
    Ok(())
}
