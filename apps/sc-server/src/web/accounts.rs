use super::*;
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{Error, SaltString},
};

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name == name.trim()
        && name.chars().count() <= 128
        && !name.chars().any(char::is_control)
}

fn hash(password: &str) -> Result<String> {
    ensure!(
        !password.is_empty() && password.len() <= 1024,
        "invalid password length"
    );
    let mut salt = [0; 16];
    getrandom::fill(&mut salt)?;
    // Argon2id v19 with independent salts. The PHC string carries all KDF parameters.
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::encode_b64(&salt)?)?
        .to_string())
}

pub(super) fn bootstrap(db: &mut Connection) -> Result<()> {
    let reset = env::var("SC_ADMIN_RESET").as_deref() == Ok("1");
    let Some(secret) = env::var_os("SC_ADMIN_PASSWORD") else {
        ensure!(!reset, "SC_ADMIN_RESET requires SC_ADMIN_PASSWORD");
        return Ok(());
    };
    let name = env::var("SC_ADMIN_USER").ok();
    ensure!(
        name.as_deref().is_none_or(valid_name),
        "invalid SC_ADMIN_USER"
    );
    let tx = db.transaction_with_behavior(Immediate)?;
    let initialized = tx.query_row(
        "SELECT password_hash IS NOT NULL FROM accounts WHERE account_id=1",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    if !initialized || reset {
        let phc = hash(
            secret
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("invalid admin password encoding"))?,
        )?;
        tx.execute(
            "UPDATE accounts SET username=coalesce(?,username),password_hash=? WHERE account_id=1",
            params![name, phc],
        )?;
    }
    tx.commit()?;
    Ok(())
}

async fn kdf<T: Send + 'static>(
    app: &App,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T, Status> {
    let permit = app
        .passwords
        .clone()
        .try_acquire_owned()
        .map_err(|_| Status::TOO_MANY_REQUESTS)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| Status::INTERNAL_SERVER_ERROR)?
    .map_err(http::failure)
}

pub(super) async fn verify(app: &App, password: String, phc: String) -> Result<(), Status> {
    let valid = kdf(app, move || {
        match Argon2::default().verify_password(password.as_bytes(), &PasswordHash::new(&phc)?) {
            Ok(()) => Ok(true),
            Err(Error::Password) => Ok(false),
            Err(e) => Err(e.into()),
        }
    })
    .await?;
    if !valid {
        return Err(Status::UNAUTHORIZED);
    }
    Ok(())
}

async fn new_hash(app: &App, password: String) -> Result<String, Status> {
    if password.is_empty() || password.len() > 1024 {
        return Err(Status::BAD_REQUEST);
    }
    kdf(app, move || hash(&password)).await
}

#[derive(Deserialize)]
pub(super) struct Password {
    current_password: String,
    new_password: String,
}
pub(super) async fn password(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Json(req): Json<Password>,
) -> Reply {
    let id = s.user()?.account_id;
    let old = web
        .app
        .query(move |db| {
            Ok(db
                .query_row(
                    "SELECT password_hash FROM accounts WHERE account_id=?",
                    [id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten())
        })
        .await
        .map_err(http::failure)?;
    if let Some(phc) = old {
        verify(&web.app, req.current_password, phc).await?;
    }
    let hash = new_hash(&web.app, req.new_password).await?;
    web.write(s, move |tx| {
        set_password(tx, id, &hash)?;
        Ok(Ok(Action::Rotate(Some(id))))
    })
    .await
}

fn set_password(tx: &Transaction<'_>, id: i64, hash: &str) -> rusqlite::Result<bool> {
    let changed = tx.execute(
        "UPDATE accounts SET password_hash=? WHERE account_id=?",
        params![hash, id],
    )?;
    tx.execute("DELETE FROM web_sessions WHERE account_id=?", [id])?;
    Ok(changed == 1)
}

#[derive(Deserialize)]
pub(super) struct Reset {
    new_password: String,
}
pub(super) async fn reset(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Path(id): Path<i64>,
    Json(req): Json<Reset>,
) -> Reply {
    s.admin()?;
    if s.user()?.account_id == id {
        return Err(Status::CONFLICT);
    }
    let hash = new_hash(&web.app, req.new_password).await?;
    web.write(s, move |tx| {
        Ok(if set_password(tx, id, &hash)? {
            Ok(Action::Done)
        } else {
            Err(Status::NOT_FOUND)
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct New {
    username: String,
    password: String,
    quota_bytes: Option<i64>,
}
pub(super) async fn create(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Json(req): Json<New>,
) -> Reply {
    s.admin()?;
    if !valid_name(&req.username) || req.quota_bytes.is_some_and(|n| n < 0) {
        return Err(Status::BAD_REQUEST);
    }
    let hash = new_hash(&web.app, req.password).await?;
    web.write(s, move |tx| {
        let id = tx
            .query_row(
                "INSERT INTO accounts(username,password_hash,quota_bytes) VALUES(?,?,?)
            ON CONFLICT(username) DO NOTHING RETURNING account_id",
                params![req.username, hash, req.quota_bytes],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        let Some(id) = id else {
            return Ok(Err(Status::CONFLICT));
        };
        tx.execute(
            "INSERT INTO spaces(space_id,account_id) VALUES(randomblob(16),?)",
            [id],
        )?;
        Ok(Ok(Action::Done))
    })
    .await
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Patch {
    Disabled { disabled: bool },
    Quota { quota_bytes: Value },
}

pub(super) async fn patch(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Path(id): Path<i64>,
    Json(req): Json<Patch>,
) -> Reply {
    s.admin()?;
    let current = s.user()?.account_id;
    web.write(s, move |tx| {
        let changed = match req {
            Patch::Disabled { disabled } => {
                if current == id {
                    return Ok(Err(Status::CONFLICT));
                }
                let changed = tx.execute(
                    "UPDATE accounts SET disabled=? WHERE account_id=?",
                    params![disabled, id],
                )?;
                if changed == 1 && disabled {
                    suspend(tx, id)?;
                    return Ok(Ok(Action::Revoke(Revocation::Account(id))));
                }
                changed
            }
            Patch::Quota { quota_bytes } => {
                let n = quota_bytes.as_i64();
                if !quota_bytes.is_null() && n.is_none_or(|n| n < 0) {
                    return Ok(Err(Status::BAD_REQUEST));
                }
                tx.execute(
                    "UPDATE accounts SET quota_bytes=? WHERE account_id=?",
                    params![n, id],
                )?
            }
        };
        Ok(if changed == 1 {
            Ok(Action::Done)
        } else {
            Err(Status::NOT_FOUND)
        })
    })
    .await
}

fn suspend(tx: &Transaction<'_>, id: i64) -> Result<()> {
    tx.execute("DELETE FROM web_sessions WHERE account_id=?", [id])?;
    tx.execute(
        "UPDATE pairing_codes SET revoked_at_ms=? WHERE consumed_at_ms IS NULL AND revoked_at_ms IS NULL
         AND space_id IN (SELECT space_id FROM spaces WHERE account_id=?)",
        params![now_ms(),id],
    )?;
    tx.execute(
        "DELETE FROM snapshot_leases WHERE space_id IN (SELECT space_id FROM spaces WHERE account_id=?)",
        [id],
    )?;
    for table in ["uploads", "reservations"] {
        tx.execute(
            &format!(
                "DELETE FROM {table} WHERE device_id IN
             (SELECT device_id FROM devices JOIN spaces USING(space_id) WHERE account_id=?)"
            ),
            [id],
        )?;
    }
    Ok(())
}

pub(super) async fn delete(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Path(id): Path<i64>,
) -> Reply {
    s.admin()?;
    if s.user()?.account_id == id {
        return Err(Status::CONFLICT);
    }
    web.write(s, move |tx| {
        suspend(tx, id)?;
        // V1 tables predate account ownership and use restrictive foreign keys.
        // Remove children first. Shared CAS files are left for mark/sweep.
        let spaces = tx
            .prepare("SELECT space_id FROM spaces WHERE account_id=?")?
            .query_map([id], |r| r.get::<_, [u8; 16]>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for sid in spaces {
            tx.execute(
                "DELETE FROM blob_roots WHERE length(owner)=48 AND substr(owner,1,16)=?",
                [sid],
            )?;
            for table in [
                "pairing_codes",
                "server_items",
                "server_events",
                "op_receipts",
                "blob_spaces",
                "grants",
                "epochs",
                "space_admin",
            ] {
                tx.execute(&format!("DELETE FROM {table} WHERE space_id=?"), [sid])?;
            }
            tx.execute(
                "DELETE FROM device_keys WHERE device_id IN
                 (SELECT device_id FROM devices WHERE space_id=?)",
                [sid],
            )?;
            tx.execute("DELETE FROM devices WHERE space_id=?", [sid])?;
            tx.execute("DELETE FROM spaces WHERE space_id=?", [sid])?;
        }
        if tx.execute("DELETE FROM accounts WHERE account_id=?", [id])? == 0 {
            return Ok(Err(Status::NOT_FOUND));
        }
        Ok(Ok(Action::Revoke(Revocation::Account(id))))
    })
    .await
}
