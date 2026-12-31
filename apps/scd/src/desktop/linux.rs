use super::*;
use std::collections::HashMap;
use zbus::{Connection, connection::Builder, zvariant::Value};

struct Tray(Client);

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
    fn activate(&self, _x: i32, _y: i32) {
        show(&self.0);
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {
        show(&self.0);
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

pub async fn integrate(mut client: Client) -> zbus::Result<()> {
    let bus = Builder::session()?
        .serve_at("/StatusNotifierItem", Tray(client.clone()))?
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
    while client.status.changed().await.is_ok() {
        let current = client.status.borrow_and_update().online;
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
