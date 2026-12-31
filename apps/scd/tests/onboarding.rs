use anyhow::{Context, Result, ensure};
use sc_ipc::{
    IpcEvent, IpcFrame, IpcRequest as Req, IpcResponse as Res, IssueInvitation, ListenMode,
    RuntimeStatus, SessionState,
    asynchronous::{self as ipc, request},
};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(12);

struct Daemon {
    root: PathBuf,
    child: Child,
}
impl Daemon {
    async fn start(root: PathBuf) -> Result<Self> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_scd"))
            .args(["daemon", "--mock"])
            .env("SC_HOME", &root)
            .env("SC_LISTEN", "127.0.0.1:0")
            .env_remove("SC_ENDPOINT")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        timeout(LIMIT, async {
            loop {
                ensure!(
                    child.try_wait()?.is_none(),
                    "daemon exited before IPC registration"
                );
                if matches!(request(&root, Req::Ping).await, Ok(Res::Ok)) {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;
        Ok(Self { root, child })
    }
    async fn stop(self) -> Result<()> {
        ok(&self.root, Req::Stop).await?;
        let output = timeout(LIMIT, self.child.wait_with_output()).await??;
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(!err.contains("syncclip://") && !err.contains("tok="));
        Ok(())
    }
}
async fn ok(root: &Path, req: Req) -> Result<()> {
    assert_eq!(timeout(LIMIT, request(root, req)).await??, Res::Ok);
    Ok(())
}
async fn status(root: &Path) -> Result<RuntimeStatus> {
    let Res::Runtime(result) = request(root, Req::Runtime).await? else {
        anyhow::bail!("runtime")
    };
    Ok(result)
}
async fn synced(root: &Path, rev: u64) -> Result<()> {
    let mut stream = ipc::connect(&sc_ipc::endpoint(root)).await?;
    ipc::write_frame(&mut stream, &IpcFrame::Request(Req::Subscribe)).await?;
    timeout(LIMIT, async {
        loop {
            let IpcFrame::Event(IpcEvent::Revision {
                online: true,
                pending: 0,
                head_rev,
                ..
            }) = ipc::read_frame(&mut stream).await?
            else {
                continue;
            };
            if head_rev >= rev {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await
    .context("sync event")?
}
fn builtin(enabled: bool) -> Req {
    Req::ConfigureBuiltin {
        enabled,
        listen_mode: ListenMode::Loopback,
        endpoint: None,
    }
}
fn issue() -> Req {
    Req::IssueInvitation(IssueInvitation {
        endpoint: String::new(),
        ttl_secs: 300,
        alt: vec![],
    })
}

#[tokio::test]
async fn supervised_onboarding_management_pause_resume_and_purge() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Daemon::start(tmp.path().join("host")).await?;
    let guest = Daemon::start(tmp.path().join("guest")).await?;
    let (a, b) = (&host.root, &guest.root);
    let pids = (host.child.id(), guest.child.id());
    assert_eq!(status(a).await?.state, SessionState::Unpaired);
    assert_eq!(status(b).await?.state, SessionState::Unpaired);
    ok(a, builtin(true)).await?;
    synced(a, 0).await?;
    let ready = status(a).await?;
    assert_eq!(ready.state, SessionState::PlainReady);
    assert!(
        ready
            .server_address
            .as_deref()
            .is_some_and(|ep| ep.starts_with("127.0.0.1:"))
    );
    let reply = sc_ui_core::control(a, issue()).await?;
    let Res::Invitation(code) = reply.response else {
        anyhow::bail!("expected invitation")
    };
    let matrix = reply.qr.context("missing QR")?;
    assert_eq!(matrix, sc_ui_core::QrMatrix::encode(&code.uri)?);
    ok(a, Req::CopyInvitation(code.uri.clone())).await?;
    assert!(request(a, Req::Push(code.uri.clone())).await.is_err());
    ok(b, Req::Pair(code.uri.clone())).await?;
    synced(b, 0).await?;
    assert_eq!(status(b).await?.state, SessionState::PlainReady);
    assert_eq!((host.child.id(), guest.child.id()), pids);
    let Res::InvitationStatus(info) = request(a, Req::InvitationStatus(code.invitation_id)).await?
    else {
        anyhow::bail!("missing status")
    };
    assert!(info.consumed_at_ms.is_some());
    let Res::Invitation(code) = request(a, issue()).await? else {
        anyhow::bail!("new invitation")
    };
    ok(a, Req::RevokeInvitation(code.invitation_id.clone())).await?;
    let Res::InvitationStatus(info) = request(a, Req::InvitationStatus(code.invitation_id)).await?
    else {
        anyhow::bail!("missing status")
    };
    assert!(info.revoked_at_ms.is_some());
    let Res::Policy(mut policy) = request(b, Req::GetPolicy).await? else {
        anyhow::bail!("policy")
    };
    policy.max_items = 250;
    assert!(matches!(request(b,Req::SetPolicy(policy)).await?,Res::Policy(p) if p.max_items==250));
    ok(b, Req::SetZoom(200)).await?;
    assert!(request(b, Req::SetZoom(201)).await.is_err());
    assert!(request(b, Req::SetZoom(49)).await.is_err());
    ok(b, Req::Pause(i64::MAX)).await?;
    assert!(status(b).await?.paused);
    assert!(request(b, Req::PullAndApply).await.is_err());
    ok(a, Req::Push("from host".into())).await?;
    synced(a, 1).await?;
    assert_eq!(request(b, Req::GetHead).await?, Res::Head(None));
    ok(b, Req::Resume).await?;
    synced(b, 1).await?;
    ok(b, Req::PullAndApply).await?;
    assert_eq!(request(b, Req::Pull).await?, Res::Text("from host".into()));
    ok(b, Req::Pause(i64::MAX)).await?;
    ok(b, Req::Push("queued".into())).await?;
    assert_eq!(status(b).await?.pending, 1);
    let path = b.join("config.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
    }
    let settings = std::fs::read_to_string(&path)?;
    assert!(!settings.contains("syncclip://") && !settings.contains("tok="));
    let restart = b.clone();
    guest.stop().await?;
    let guest = Daemon::start(restart).await?;
    let b = &guest.root;
    let saved = status(b).await?;
    assert!(saved.paused && !saved.online);
    assert_eq!(saved.pending, 1);
    assert!(matches!(request(b,Req::GetConfig).await?,Res::Config(c) if c.ui_zoom_percent==200));
    ok(b, Req::Resume).await?;
    synced(a, 2).await?;
    synced(b, 2).await?;
    let Res::Page(page) = request(a, Req::Query(Default::default())).await? else {
        anyhow::bail!("history")
    };
    assert_eq!(page.rows.len(), 2);
    assert!(page.rows.iter().all(|r| !r.preview.contains("syncclip://")));
    ok(
        a,
        Req::PurgeItems(page.rows.iter().map(|r| r.item_id).collect()),
    )
    .await?;
    assert!(
        matches!(request(a,Req::Query(Default::default())).await?,Res::Page(p) if p.rows.is_empty())
    );
    synced(b, 3).await?;
    synced(a, 3).await?;
    assert!(
        matches!(request(b,Req::Query(Default::default())).await?,Res::Page(p) if p.rows.is_empty())
    );
    let Res::Devices(devices) = request(a, Req::Devices).await? else {
        anyhow::bail!("devices")
    };
    assert_eq!(devices.len(), 2);
    let member = devices.into_iter().find(|d| !d.current).context("guest")?;
    ok(a, Req::RevokeDevice(member.device_id)).await?;
    assert!(request(b, Req::Capabilities).await.is_err());
    guest.stop().await?;
    let identity = std::fs::read(a.join("device"))?;
    ok(a, builtin(false)).await?;
    assert!(status(a).await?.server_address.is_none());
    ok(a, builtin(true)).await?;
    synced(a, 3).await?;
    assert_eq!(std::fs::read(a.join("device"))?, identity);
    let restart = a.clone();
    host.stop().await?;
    let host = Daemon::start(restart).await?;
    synced(&host.root, 3).await?;
    assert_eq!(std::fs::read(host.root.join("device"))?, identity);
    assert!(matches!(request(&host.root,Req::Devices).await?,Res::Devices(d) if d.len()==2));
    // The built-in server's rejection must reach IPC with its original code.
    for _ in 0..10 {
        assert!(matches!(
            request(&host.root, issue()).await?,
            Res::Invitation(_)
        ));
    }
    assert!(
        request(&host.root, issue())
            .await
            .is_err_and(|e| e.to_string().contains("429"))
    );
    host.stop().await
}

#[tokio::test]
async fn vault_lifecycle_keeps_ipc_and_roster_live_across_lock() -> Result<()> {
    use sc_ipc::SecretText;
    let tmp = tempfile::tempdir()?;
    let host = Daemon::start(tmp.path().join("owner")).await?;
    let guest = Daemon::start(tmp.path().join("member")).await?;
    let (a, b) = (&host.root, &guest.root);
    let secret = |s: &str| Some(SecretText(s.to_owned()));
    let create = |passphrase| Req::VaultCreate {
        uri: None,
        listen_mode: ListenMode::Loopback,
        endpoint: None,
        passphrase,
        remember_keystore: false,
    };
    assert!(request(a, create(None)).await.is_err());
    ok(a, create(secret("admin"))).await?;
    synced(a, 0).await?;
    let Res::Vault(info) = request(a, Req::VaultInfo).await? else {
        anyhow::bail!("vault info")
    };
    assert!(
        info.exists && info.sole_admin && info.admin && info.unlocked && info.has_passphrase_slot
    );
    assert_eq!(info.key_epoch, 1);
    let Res::RecoveryCode(code) = request(a, Req::VaultRecoveryCode).await? else {
        anyhow::bail!("recovery")
    };
    assert!(code.0.starts_with("scvault1"));
    let Res::Invitation(invite) = request(a, issue()).await? else {
        anyhow::bail!("invite")
    };
    let mut stream = ipc::connect(&sc_ipc::endpoint(a)).await?;
    ipc::write_frame(&mut stream, &IpcFrame::Request(Req::Subscribe)).await?;
    ok(
        b,
        Req::VaultJoin {
            uri: SecretText(invite.uri),
            admin_signing_hex: None,
            passphrase: secret("guest"),
            remember_keystore: false,
        },
    )
    .await?;
    assert_eq!(status(b).await?.state, SessionState::VaultPendingApproval);
    timeout(LIMIT, async {
        loop {
            if matches!(
                ipc::read_frame(&mut stream).await?,
                IpcFrame::Event(IpcEvent::RosterChanged { pending: 1 })
            ) {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await??;
    assert_eq!(status(a).await?.pending_approvals, 1);
    let Res::Vault(info) = request(a, Req::VaultInfo).await? else {
        anyhow::bail!("missing pending member")
    };
    assert_eq!(info.pending_devices.len(), 1);
    ok(
        b,
        Req::VaultRecover {
            code,
            passphrase: None,
            remember_keystore: false,
        },
    )
    .await?;
    assert_eq!(status(b).await?.state, SessionState::VaultPendingApproval);
    ok(
        a,
        Req::VaultApprove(info.pending_devices[0].device_id.clone()),
    )
    .await?;
    synced(b, 0).await?;
    assert_eq!(status(b).await?.state, SessionState::VaultReady);
    assert_eq!(status(a).await?.pending_approvals, 0);
    ok(a, Req::VaultRotate).await?;
    ok(a, Req::Push("vault secret".into())).await?;
    synced(b, 1).await?;
    assert_eq!(
        request(b, Req::Pull).await?,
        Res::Text("vault secret".into())
    );
    let change = |next: &str| Req::VaultChangePassphrase {
        current: secret("admin"),
        next: SecretText(next.into()),
    };
    assert!(request(a, change("")).await.is_err());
    ok(a, change("updated")).await?;
    ok(a, Req::LockVault).await?;
    let locked = status(a).await?;
    assert!(locked.encrypted && !locked.online);
    assert_eq!(locked.state, SessionState::VaultLocked);
    assert!(request(a, Req::Pull).await.is_err());
    let unlock = |pass| Req::VaultUnlock {
        passphrase: secret(pass),
        remember_keystore: false,
    };
    assert!(request(a, unlock("admin")).await.is_err());
    ok(a, unlock("updated")).await?;
    synced(a, 1).await?;
    assert_eq!(
        request(a, Req::Pull).await?,
        Res::Text("vault secret".into())
    );
    guest.stop().await?;
    host.stop().await
}

#[tokio::test]
async fn batch_patch_validates_first_and_uses_each_records_revision() -> Result<()> {
    use sc_model::RecordPatch;
    let tmp = tempfile::tempdir()?;
    let daemon = Daemon::start(tmp.path().join("batch")).await?;
    let a = &daemon.root;
    assert!(request(a, Req::OpenWebAdmin).await.is_err());
    ok(a, builtin(true)).await?;
    synced(a, 0).await?;
    for (rev, text) in [(1, "one"), (2, "two")] {
        ok(a, Req::Push(text.into())).await?;
        synced(a, rev).await?;
    }
    let Res::Page(page) = request(a, Req::Query(Default::default())).await? else {
        anyhow::bail!("page")
    };
    let ids = page.rows.iter().map(|r| r.item_id).collect::<Vec<_>>();
    assert_eq!(ids.len(), 2);
    let patch = RecordPatch {
        starred: Some(true),
        pinned: Some(true),
        ..Default::default()
    };
    assert!(
        request(
            a,
            Req::BatchPatch {
                item_ids: vec![ids[0]; 101],
                patch: patch.clone()
            }
        )
        .await
        .is_err()
    );
    assert_eq!(
        request(
            a,
            Req::BatchPatch {
                item_ids: vec![ids[0], ids[1], ids[0]],
                patch
            }
        )
        .await?,
        Res::BatchUpdated(2)
    );
    for deleted in [true, false] {
        assert_eq!(
            request(
                a,
                Req::BatchPatch {
                    item_ids: ids.clone(),
                    patch: RecordPatch {
                        deleted: Some(deleted),
                        ..Default::default()
                    }
                }
            )
            .await?,
            Res::BatchUpdated(2)
        );
        let Res::Page(page) = request(a, Req::Query(Default::default())).await? else {
            anyhow::bail!("page")
        };
        assert_eq!(page.rows.len(), if deleted { 0 } else { 2 });
        assert!(page.rows.iter().all(|r| r.starred && r.pinned));
    }
    daemon.stop().await
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires an isolated Secret Service with an unlocked default keyring"]
async fn os_only_member_restarts_and_can_retire_the_real_secret_service_entry() -> Result<()> {
    use sc_ipc::SecretText;
    let tmp = tempfile::tempdir()?;
    let host = Daemon::start(tmp.path().join("owner")).await?;
    let guest = Daemon::start(tmp.path().join("member")).await?;
    let a = &host.root;
    let b = guest.root.clone();
    ok(
        a,
        Req::VaultCreate {
            uri: None,
            listen_mode: ListenMode::Loopback,
            endpoint: None,
            passphrase: Some(SecretText("admin".into())),
            remember_keystore: false,
        },
    )
    .await?;
    synced(a, 0).await?;
    let Res::Invitation(invite) = request(a, issue()).await? else {
        anyhow::bail!("expected invite")
    };
    ok(
        &b,
        Req::VaultJoin {
            uri: SecretText(invite.uri),
            admin_signing_hex: None,
            passphrase: None,
            remember_keystore: true,
        },
    )
    .await?;
    let Res::Vault(info) = request(&b, Req::VaultInfo).await? else {
        anyhow::bail!("missing vault")
    };
    assert!(info.has_os_slot && !info.has_passphrase_slot && info.keystore_available);
    guest.stop().await?;
    let guest = Daemon::start(b.clone()).await?;
    assert_eq!(status(&b).await?.state, SessionState::VaultPendingApproval);
    let fallback = || Some(SecretText("local fallback".into()));
    ok(
        &b,
        Req::VaultSetKeystore {
            enabled: false,
            passphrase: fallback(),
        },
    )
    .await?;
    ok(&b, Req::LockVault).await?;
    assert!(
        request(
            &b,
            Req::VaultUnlock {
                passphrase: None,
                remember_keystore: false
            }
        )
        .await
        .is_err()
    );
    ok(
        &b,
        Req::VaultUnlock {
            passphrase: fallback(),
            remember_keystore: false,
        },
    )
    .await?;
    let Res::Vault(info) = request(&b, Req::VaultInfo).await? else {
        anyhow::bail!("vault")
    };
    assert!(info.has_passphrase_slot && !info.has_os_slot);
    guest.stop().await?;
    host.stop().await
}

#[tokio::test]
async fn builtin_switch_preserves_plain_profile_and_rebinds_locked_vault_after_restart()
-> Result<()> {
    use sc_ipc::SecretText;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("owner");
    let daemon = Daemon::start(root.clone()).await?;
    ok(&root, builtin(true)).await?;
    synced(&root, 0).await?;
    ok(&root, Req::Push("plain".into())).await?;
    synced(&root, 1).await?;
    let mut code = sc_core::vault::DeviceKeys::owner()?.recovery_code()?;
    let recover = Req::VaultRecover {
        code: SecretText(std::mem::take(&mut *code)),
        passphrase: None,
        remember_keystore: false,
    };
    let error = request(&root, recover).await.expect_err("plain profile");
    assert!(error.to_string().contains("join a vault first"));
    let device = std::fs::read(root.join("device"))?;
    let pass = || Some(SecretText("secret".into()));
    ok(
        &root,
        Req::VaultCreate {
            uri: None,
            listen_mode: ListenMode::Loopback,
            endpoint: None,
            passphrase: pass(),
            remember_keystore: false,
        },
    )
    .await?;
    synced(&root, 0).await?;
    assert_eq!(request(&root, Req::GetHead).await?, Res::Head(None));
    assert_eq!(std::fs::read(root.join("device"))?, device);
    assert!(root.join("client.db").is_file() && root.join("server/server.db").is_file());
    ok(&root, Req::Push("cipher".into())).await?;
    synced(&root, 1).await?;
    daemon.stop().await?;
    let daemon = Daemon::start(root.clone()).await?;
    assert_eq!(status(&root).await?.state, SessionState::VaultLocked);
    ok(
        &root,
        Req::VaultUnlock {
            passphrase: pass(),
            remember_keystore: false,
        },
    )
    .await?;
    synced(&root, 1).await?;
    assert_eq!(request(&root, Req::Pull).await?, Res::Text("cipher".into()));
    daemon.stop().await
}
