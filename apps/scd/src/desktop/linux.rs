use super::*;
use std::collections::HashMap;
use tokio::sync::watch;
use zbus::{Connection, connection::Builder, zvariant::Value};

struct Tray(watch::Receiver<Option<Client>>);

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Tray {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "syncclipboard"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "SyncClipboard"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        "edit-paste"
    }
    #[zbus(property)]
    fn menu(&self) -> zbus::zvariant::ObjectPath<'static> {
        zbus::zvariant::ObjectPath::from_static_str_unchecked("/MenuBar")
    }
    fn activate(&self, _x: i32, _y: i32) {
        if let Some(client) = self.0.borrow().as_ref() {
            show(client);
        } else {
            dispatch(HISTORY);
        }
    }
    fn secondary_activate(&self, x: i32, y: i32) {
        self.activate(x, y);
    }
}

async fn notify(bus: &Connection, summary: &str) -> zbus::Result<()> {
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
    bus.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "Notify",
        &(
            "SyncClipboard",
            0u32,
            "edit-paste",
            summary,
            "",
            Vec::<&str>::new(),
            hints,
            3500i32,
        ),
    )
    .await?;
    Ok(())
}

pub async fn integrate(active: watch::Receiver<Option<Client>>) -> zbus::Result<()> {
    let mut state = TRAY_STATE.subscribe();
    let menu = Menu::default();
    let bus = Builder::session()?
        .serve_at("/StatusNotifierItem", Tray(active))?
        .serve_at("/MenuBar", menu)?
        .build()
        .await?;
    let register = bus.call_method(
        Some("org.kde.StatusNotifierWatcher"),
        "/StatusNotifierWatcher",
        Some("org.kde.StatusNotifierWatcher"),
        "RegisterStatusNotifierItem",
        &("/StatusNotifierItem",),
    );
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), register).await;
    let mut online = false;
    let iface = bus.object_server().interface::<_, Menu>("/MenuBar").await?;
    while state.changed().await.is_ok() {
        let current = state.borrow_and_update().online;
        let revision = iface
            .get()
            .await
            .revision
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        Menu::layout_updated(iface.signal_emitter(), revision, 0).await?;
        if current != online {
            online = current;
            let _ = notify(
                &bus,
                if online {
                    "剪贴板同步已连接"
                } else {
                    "剪贴板同步已断开"
                },
            )
            .await;
        }
    }
    Ok(())
}

use zbus::zvariant::{OwnedValue, Str};
type Props = HashMap<String, OwnedValue>;
type Layout = (i32, Props, Vec<OwnedValue>);

#[derive(Default)]
struct Menu {
    revision: std::sync::atomic::AtomicU32,
}

fn props(label: String, enabled: bool, requested: &[String]) -> Props {
    let mut p = Props::new();
    p.insert("label".into(), Str::from(label).into());
    p.insert("enabled".into(), enabled.into());
    p.insert("visible".into(), true.into());
    if !requested.is_empty() {
        p.retain(|key, _| requested.contains(key));
    }
    p
}

fn layout(
    parent: i32,
    depth: i32,
    fields: &[String],
    entries: Vec<(i32, String, bool)>,
) -> zbus::fdo::Result<Layout> {
    let mut root = Props::new();
    let mut children = Vec::new();
    if fields.is_empty() || fields.iter().any(|s| s == "children-display") {
        root.insert("children-display".into(), Str::from("submenu").into());
    }
    for (id, label, enabled) in entries {
        let row: Layout = (id, props(label, enabled, fields), vec![]);
        if parent == id {
            return Ok(row);
        }
        if parent == 0 && depth != 0 {
            children.push(
                OwnedValue::try_from(Value::from(row))
                    .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?,
            );
        }
    }
    if parent != 0 {
        return Err(zbus::fdo::Error::InvalidArgs("unknown menu item".into()));
    }
    Ok((0, root, children))
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        vec![]
    }
    fn get_layout(
        &self,
        parent: i32,
        depth: i32,
        fields: Vec<String>,
    ) -> zbus::fdo::Result<(u32, Layout)> {
        Ok((
            self.revision.load(std::sync::atomic::Ordering::Relaxed),
            layout(parent, depth, &fields, menu())?,
        ))
    }
    fn get_group_properties(&self, ids: Vec<i32>, fields: Vec<String>) -> Vec<(i32, Props)> {
        menu()
            .into_iter()
            .filter(|(id, _, _)| ids.is_empty() || ids.contains(id))
            .map(|(id, label, enabled)| (id, props(label, enabled, &fields)))
            .collect()
    }
    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
        layout(id, 0, &[], menu())?
            .1
            .remove(&name)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(name))
    }
    fn event(
        &self,
        id: i32,
        event: String,
        _data: OwnedValue,
        _timestamp: u32,
    ) -> zbus::fdo::Result<()> {
        if event == "clicked" {
            if !menu()
                .iter()
                .any(|(key, _, enabled)| *key == id && *enabled)
            {
                return Err(zbus::fdo::Error::InvalidArgs("disabled item".into()));
            }
            dispatch(id);
        }
        Ok(())
    }
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        events
            .into_iter()
            .filter_map(|(id, event, value, time)| {
                self.event(id, event, value, time).err().map(|_| id)
            })
            .collect()
    }
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }
    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (vec![], vec![])
    }
    #[zbus(signal)]
    async fn layout_updated(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

#[test]
fn dbusmenu_layout_and_pause_state() -> zbus::fdo::Result<()> {
    use zbus::zvariant::Type;
    assert_eq!(Layout::SIGNATURE.to_string(), "(ia{sv}av)");
    for paused in [false, true] {
        let entries = menu_for(TrayState {
            paired: true,
            online: true,
            paused,
            ..Default::default()
        });
        assert_eq!(entries.iter().any(|(id, _, _)| *id == RESUME), paused);
        assert_eq!(entries.iter().any(|(id, _, _)| *id == PAUSE), !paused);
        assert_eq!(
            layout(0, -1, &[], entries)?.2.len(),
            if paused { 8 } else { 10 }
        );
    }
    Ok(())
}

#[tokio::test]
async fn private_bus_exports_menu_and_live_layout() -> anyhow::Result<()> {
    use anyhow::Context;
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use zbus::zvariant::OwnedObjectPath;
    let mut child = tokio::process::Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().context("bus pipe")?).lines();
    let address = lines.next_line().await?.context("session address")?;
    let server = Builder::address(address.as_str())?
        .serve_at("/StatusNotifierItem", Tray(watch::channel(None).1))?
        .serve_at("/MenuBar", Menu::default())?
        .build()
        .await?;
    let client = Builder::address(address.as_str())?.build().await?;
    let name = server.unique_name().context("bus name")?.as_str();
    let tray = zbus::Proxy::new(
        &client,
        name,
        "/StatusNotifierItem",
        "org.kde.StatusNotifierItem",
    )
    .await?;
    let path: OwnedObjectPath = tray.get_property("Menu").await?;
    assert_eq!(path.as_str(), "/MenuBar");
    let proxy = zbus::Proxy::new(&client, name, path.as_str(), "com.canonical.dbusmenu").await?;
    for paused in [false, true] {
        update(TrayState {
            paired: true,
            online: true,
            paused,
            pending: 3,
            ..Default::default()
        });
        let (_, root): (u32, Layout) = proxy
            .call("GetLayout", &(0_i32, -1_i32, Vec::<String>::new()))
            .await?;
        assert_eq!(root.2.len(), if paused { 8 } else { 10 });
        let props: Vec<(i32, Props)> = proxy
            .call(
                "GetGroupProperties",
                &(vec![1, UPLOAD, RESUME], vec!["label", "enabled"]),
            )
            .await?;
        let mut rows: HashMap<_, _> = props.into_iter().collect();
        assert_eq!(rows.contains_key(&RESUME), paused);
        assert_eq!(
            bool::try_from(
                rows.get_mut(&UPLOAD)
                    .context("upload")?
                    .remove("enabled")
                    .context("enabled")?
            )?,
            !paused
        );
        let status = String::try_from(
            rows.get_mut(&1)
                .context("status")?
                .remove("label")
                .context("label")?,
        )?;
        assert!(status.contains("待发送 3"));
        assert_eq!(status.contains("暂停"), paused);
    }
    child.kill().await?;
    Ok(())
}
