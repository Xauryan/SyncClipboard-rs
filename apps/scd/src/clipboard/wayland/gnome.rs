use super::*;
use futures_util::StreamExt;

const NAME: &str = "org.syncclipboard.GnomeBridge";
const PATH: &str = "/org/syncclipboard/GnomeBridge";
const WAIT: Duration = Duration::from_secs(3);

// Shell can release the name or unexport the object during a method call.
// Skip that copy rather than replaying stale clipboard data after unlock.
async fn bridge_call<T>(call: impl Future<Output = zbus::Result<T>>) -> Result<Option<T>> {
    match timeout(WAIT, call).await {
        Ok(Ok(value)) => Ok(Some(value)),
        Err(_) => Ok(None),
        Ok(Err(zbus::Error::MethodError(name, ..)))
            if matches!(
                name.as_str(),
                "org.syncclipboard.GnomeBridge.Denied"
                    | "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.UnknownObject"
                    | "org.freedesktop.DBus.Error.NoReply"
            ) =>
        {
            Ok(None)
        }
        Ok(Err(error)) => Err(error.into()),
    }
}

static CLIENT: std::sync::Mutex<Option<zbus::Connection>> = std::sync::Mutex::new(None);
pub(super) async fn current() -> Result<Read> {
    let bus = CLIENT
        .lock()
        .expect("GNOME bridge")
        .clone()
        .context("GNOME bridge unavailable")?;
    let proxy = zbus::Proxy::new(&bus, NAME, PATH, NAME).await?;
    let text: String = proxy.call("ReadText", &()).await?;
    Ok(Read::Text(text))
}

pub(super) async fn run(
    bus: zbus::Connection,
    mut reads: Reads,
    mut writes: Writes,
    capability: &watch::Sender<String>,
) -> Result<()> {
    let proxy = zbus::Proxy::new(&bus, NAME, PATH, NAME).await?;
    let mut owners = proxy.receive_owner_changed().await?;
    let dbus = zbus::fdo::DBusProxy::new(&bus).await?;
    bus.request_name("org.syncclipboard.GnomeClient").await?;
    *CLIENT.lock().expect("GNOME bridge") = Some(bus.clone());
    let mut changes = proxy.receive_signal("Changed").await?;
    // Subscribe before sampling ownership. Shell may start or enable the
    // extension long after scd has connected to the session bus.
    let mut active = dbus.name_has_owner(NAME.try_into()?).await?;
    let report = |active: bool| {
        capability.send_replace(if active {
            "gnome-bridge".into()
        } else {
            "limited (GNOME clipboard extension paused)".into()
        });
    };
    report(active);
    let mut echo: Option<Write> = None;
    loop {
        tokio::select! {
            biased;
            result = reads.session_changed() => { result?; echo = None; }
            owner = owners.next() => {
                active = owner.context("clipboard bus disconnected")?.is_some();
                echo = None;
                report(active);
            }
            event = changes.next(), if active => {
                event.context("clipboard bus disconnected")?;
                reads.changed();
                if !reads.enabled(){echo=None;continue;}
                let Some(text): Option<String> = bridge_call(proxy.call("ReadText", &())).await? else {
                    echo = None;
                    continue;
                };
                let read = match echo.take() {
                    Some(write) if text == write.text => Read::Echo(write),
                    _ if ContentPolicy::default().allows(&text, false) => Read::Text(text),
                    _ => continue,
                };
                reads.sender.send(read).await?;
            }
            write = writes.recv() => {
                let Some(write) = write else { return Ok(()) };
                if !active || !reads.valid(&write) || write.image.is_some() || !ContentPolicy::default().allows(&write.text, false) {
                    continue;
                }
                echo = bridge_call(proxy.call("WriteText", &(write.text.as_str(),))).await?
                    .map(|()| write);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use zbus::connection::Builder;

    struct Mock {
        text: watch::Sender<String>,
        fail_read: bool,
        fail_write: bool,
    }

    #[zbus::interface(name = "org.syncclipboard.GnomeBridge")]
    impl Mock {
        fn read_text(&mut self) -> zbus::fdo::Result<String> {
            if std::mem::take(&mut self.fail_read) {
                return Err(zbus::fdo::Error::UnknownObject(PATH.into()));
            }
            Ok(self.text.borrow().clone())
        }
        fn write_text(&mut self, text: String) -> zbus::fdo::Result<()> {
            if std::mem::take(&mut self.fail_write) {
                return Err(zbus::fdo::Error::ServiceUnknown(NAME.into()));
            }
            self.text.send_replace(text);
            Ok(())
        }
    }

    async fn extension(
        address: &str,
        text: &watch::Sender<String>,
        restarting: bool,
    ) -> Result<zbus::Connection> {
        let mock = Mock {
            text: text.clone(),
            fail_read: restarting,
            fail_write: restarting,
        };
        Ok(Builder::address(address)?
            .name(NAME)?
            .serve_at(PATH, mock)?
            .build()
            .await?)
    }

    async fn changed(service: &zbus::Connection) -> Result<()> {
        service
            .emit_signal(None::<&str>, PATH, NAME, "Changed", &())
            .await?;
        Ok(())
    }

    fn write(receipt: u64, text: &str) -> Write {
        Write {
            file: None,
            receipt,
            activated: false,
            text: text.into(),
            image: None,
            html: None,
        }
    }

    #[tokio::test]
    async fn gnome_session_bus_roundtrip() -> Result<()> {
        // Use a private bus. Never inspect or replace the desktop clipboard.
        let mut child = tokio::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .spawn()?;
        let mut lines = BufReader::new(child.stdout.take().context("bus output")?).lines();
        let address = timeout(WAIT, lines.next_line())
            .await??
            .context("session address")?;
        let (text, mut written) = watch::channel("来自 GNOME".to_owned());
        let bus = Builder::address(address.as_str())?.build().await?;
        let (tx, mut reads) = mpsc::channel(2);
        let (writes, rx) = mpsc::channel(1);
        let (state, mut status) = watch::channel(String::new());
        let task = tokio::spawn(async move {
            run(
                bus,
                Reads {
                    sender: tx,
                    session: None,
                },
                rx,
                &state,
            )
            .await
        });
        timeout(WAIT, status.changed()).await??;
        assert!(status.borrow().starts_with("limited"));
        writes.send(write(1, "before registration")).await?;
        drop(timeout(WAIT, writes.reserve()).await??);
        let service = extension(&address, &text, false).await?;
        timeout(WAIT, status.changed()).await??;
        assert_eq!(&*status.borrow(), "gnome-bridge");
        changed(&service).await?;
        assert!(matches!(timeout(WAIT,reads.recv()).await?,Some(Read::Text(s)) if s=="来自 GNOME"));
        writes.send(write(7, "来自 scd")).await?;
        timeout(WAIT, written.changed()).await??;
        assert_eq!(&*written.borrow(), "来自 scd");
        changed(&service).await?;
        assert!(matches!(timeout(WAIT,reads.recv()).await?,Some(Read::Echo(w)) if w.receipt==7));

        // Lock before receiving this write's echo. A new owner with the same text
        // must be treated as an external copy, not a delayed write receipt.
        writes.send(write(8, "锁屏前")).await?;
        timeout(WAIT, written.changed()).await??;
        drop(service);
        timeout(WAIT, status.changed()).await??;
        assert_eq!(
            &*status.borrow(),
            "limited (GNOME clipboard extension paused)"
        );
        writes.send(write(9, "锁屏期间")).await?;
        drop(timeout(WAIT, writes.reserve()).await??);

        let service = extension(&address, &text, true).await?;
        timeout(WAIT, status.changed()).await??;
        assert_eq!(&*status.borrow(), "gnome-bridge");
        // The first method call in each direction races service registration.
        changed(&service).await?;
        changed(&service).await?;
        assert!(matches!(timeout(WAIT,reads.recv()).await?,Some(Read::Text(s)) if s=="锁屏前"));
        writes.send(write(10, "注册中")).await?;
        writes.send(write(11, "解锁后")).await?;
        timeout(WAIT, written.changed()).await??;
        assert_eq!(&*written.borrow(), "解锁后");
        changed(&service).await?;
        assert!(matches!(timeout(WAIT,reads.recv()).await?,Some(Read::Echo(w)) if w.receipt==11));
        drop(writes);
        timeout(WAIT, task).await???;
        child.kill().await?;
        Ok(())
    }
}
