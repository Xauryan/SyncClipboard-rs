use super::*;
use axum::http::{HeaderMap, Method, uri::Authority};
use std::net::IpAddr;

pub(super) fn nonce() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(hex::encode(bytes))
}

impl Web {
    pub(super) fn same_origin(&self, request: &Request) -> bool {
        let h = request.headers();
        let authority = request.uri().authority().map(Authority::as_str);
        let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
        let Some(raw) = host.or(authority) else {
            return false;
        };
        let Ok(addr) = raw.parse::<Authority>() else {
            return false;
        };
        if raw.contains('@')
            || authority.is_some_and(|a| !a.eq_ignore_ascii_case(raw))
            || h.get_all(header::HOST).iter().count() > 1
        {
            return false;
        }
        // Local control cannot be reached through a DNS rebinding hostname.
        if !self.proxy && self.address.ip().to_canonical().is_loopback() {
            let host = addr.host().trim_matches(['[', ']']);
            if !(host.eq_ignore_ascii_case("localhost")
                || host
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.to_canonical().is_loopback()))
            {
                return false;
            }
        }
        let mut origins = h.get_all(header::ORIGIN).iter();
        let Some(origin) = origins.next() else {
            return matches!(*request.method(), Method::GET | Method::HEAD);
        };
        let scheme = if self.secure { "https" } else { "http" };
        origins.next().is_none()
            && origin
                .as_bytes()
                .eq_ignore_ascii_case(format!("{scheme}://{raw}").as_bytes())
    }

    fn cookie_name(&self) -> String {
        format!("sc_web_{}", self.address.port())
    }

    pub(super) fn cookie(&self, response: &mut Response, key: &str) {
        let secure = if self.secure { "; Secure" } else { "" };
        let cookie = format!(
            "{}={key}; Path=/api/web; HttpOnly; SameSite=Strict{secure}",
            self.cookie_name()
        );
        response
            .headers_mut()
            .insert(header::SET_COOKIE, cookie.parse().expect("hex cookie"));
    }

    fn key(&self, h: &HeaderMap) -> Option<[u8; 32]> {
        let name = self.cookie_name();
        let value = h
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|p| p.trim().split_once('='))
            .find_map(|(k, v)| (k == name && v.len() == 64).then_some(v))?;
        Some(*blake3::keyed_hash(&self.cookie_key, value.as_bytes()).as_bytes())
    }
}

#[derive(Clone)]
pub(super) struct Session {
    pub id: [u8; 32],
    csrf: String,
    user: Option<User>,
}

impl Session {
    pub fn user(&self) -> Result<User, Status> {
        self.user.ok_or(Status::UNAUTHORIZED)
    }
    pub fn admin(&self) -> Result<(), Status> {
        if self.user()?.permissions != Permissions::Admin {
            return Err(Status::FORBIDDEN);
        }
        Ok(())
    }

    fn find(db: &Connection, id: [u8; 32]) -> rusqlite::Result<Option<Self>> {
        db.query_row(
            "SELECT csrf,w.account_id,role FROM web_sessions w
             LEFT JOIN accounts a USING(account_id)
             WHERE id=? AND expires>? AND (w.account_id IS NULL OR NOT disabled)",
            params![id, now_ms()],
            |r| {
                let role = r.get::<_, Option<String>>(2)?;
                let user = r.get::<_, Option<i64>>(1)?.map(|account_id| Principal {
                    account_id,
                    permissions: if role.as_deref() == Some("admin") {
                        Permissions::Admin
                    } else {
                        Permissions::User
                    },
                    space: (),
                    id: (),
                    key_epoch: None,
                });
                Ok(Self {
                    id,
                    csrf: r.get(0)?,
                    user,
                })
            },
        )
        .optional()
    }

    pub fn current(&self, db: &Connection) -> rusqlite::Result<bool> {
        Ok(Self::find(db, self.id)?.is_some_and(|new| {
            new.user.map(|u| (u.account_id, u.permissions))
                == self.user.map(|u| (u.account_id, u.permissions))
        }))
    }
}

pub(super) fn create(
    db: &Connection,
    cookie_key: &[u8; 32],
    account: Option<i64>,
) -> Result<(String, String)> {
    let (key, csrf) = (nonce()?, nonce()?);
    let now = now_ms();
    db.execute("DELETE FROM web_sessions WHERE expires<=?", [now])?;
    let ttl = if account.is_none() {
        db.execute("DELETE FROM web_sessions WHERE id IN
            (SELECT id FROM web_sessions WHERE account_id IS NULL ORDER BY expires DESC LIMIT -1 OFFSET 1023)",[])?;
        600_000
    } else {
        43_200_000
    };
    db.execute(
        "INSERT INTO web_sessions VALUES(?,?,?,?)",
        params![
            blake3::keyed_hash(cookie_key, key.as_bytes()).as_bytes(),
            csrf,
            account,
            now + ttl
        ],
    )?;
    Ok((key, csrf))
}

pub(super) async fn authorize(
    State(web): State<Arc<Web>>,
    mut request: Request,
    next: Next,
) -> Reply {
    let h = request.headers();
    if h.get("x-sc-web").is_none_or(|v| v != "1") {
        return Err(Status::FORBIDDEN);
    }
    let id = web.key(h).ok_or(Status::FORBIDDEN)?;
    let s = web
        .app
        .query(move |db| Ok(Session::find(db, id)?))
        .await
        .map_err(http::failure)?
        .ok_or(Status::FORBIDDEN)?;
    let csrf = h.get("x-csrf-token").ok_or(Status::FORBIDDEN)?;
    #[expect(
        deprecated,
        reason = "use ring 0.17's slice comparison for the CSRF nonce"
    )]
    ring::constant_time::verify_slices_are_equal(csrf.as_bytes(), s.csrf.as_bytes())
        .map_err(|_| Status::FORBIDDEN)?;
    request.extensions_mut().insert(s);
    Ok(next.run(request).await)
}

pub(super) async fn get(State(web): State<Arc<Web>>, headers: HeaderMap) -> Reply {
    let key = web.key(&headers);
    let cookie_key = web.cookie_key;
    let app = web.app.clone();
    let (cookie, data) = web
        .app
        .query(move |db| {
            let session = key.map(|id| Session::find(db, id)).transpose()?.flatten();
            let Some(s) = session else {
                let (key, csrf) = create(db, &cookie_key, None)?;
                return Ok((Some(key), json!({"csrf":csrf,"user":null})));
            };
            let mut data = json!({"csrf":s.csrf,"user":null});
            if let Some(user) = s.user {
                let tx = db.transaction()?;
                data["user"] = account(&tx, user.account_id, false)?;
                data["spaces"] = spaces(&tx, &app.endpoint, user.account_id)?;
                if user.permissions == Permissions::Admin {
                    data["admin"] = admin(&tx, &app.quota)?;
                }
                tx.commit()?;
            }
            Ok((None, data))
        })
        .await
        .map_err(http::failure)?;
    let mut response = Json(data).into_response();
    if let Some(key) = cookie {
        web.cookie(&mut response, &key);
    }
    Ok(response)
}

fn spaces(db: &Connection, endpoint: &str, account: i64) -> rusqlite::Result<Value> {
    let mut list =
        db.prepare("SELECT space_id,space_mode FROM spaces WHERE account_id=? ORDER BY rowid")?;
    let mut devices = db.prepare(
        "SELECT device_id,name,revoked_at IS NOT NULL FROM devices WHERE space_id=? ORDER BY rowid",
    )?;
    let mut rows = list.query([account])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let sid = SpaceId(row.get(0)?);
        let mode = if row.get(1)? { "encrypted" } else { "plain" };
        let paired = devices
            .query_map([sid.0], |r| {
                Ok(json!({
                    "id":hex::encode(r.get::<_,[u8;16]>(0)?),
                    "name":r.get::<_,String>(1)?,
                    "revoked":r.get::<_,bool>(2)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        result.push(json!({
            "id":hex::encode(sid.0),
            "name":hex::encode(&sid.0[..4]),
            "mode":mode,
            "endpoint":endpoint,
            "devices":paired,
            "policy":policy::read(db,Some(sid))?,
        }));
    }
    Ok(Value::Array(result))
}

fn admin(db: &Connection, quota: &quota::Quota) -> Result<Value> {
    let disk = fs2::statvfs(&quota.path)?;
    let accounts = db
        .prepare("SELECT account_id FROM accounts ORDER BY account_id")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .map(|id| account(db, id?, true))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({
        "disk_used_bytes":disk.total_space().saturating_sub(disk.free_space()),
        "disk_total_bytes":disk.total_space(),
        "used_bytes":quota::physical(db)?,
        "quota_bytes":quota.limit,
        "accounts":accounts,
        "policy":policy::read(db,None)?,
    }))
}

fn account(db: &Connection, id: i64, admin: bool) -> rusqlite::Result<Value> {
    db.query_row(
        "SELECT username,role,quota_bytes,disabled FROM accounts WHERE account_id=?",
        [id],
        |r| {
            let mut user = json!({
                "id":id.to_string(),
                "username":r.get::<_,String>(0)?,
                "role":r.get::<_,String>(1)?,
                "quota_bytes":r.get::<_,Option<i64>>(2)?,
                "used_bytes":quota::logical(db,id)?,
            });
            if admin {
                user["disabled"] = Value::Bool(r.get(3)?);
            }
            Ok(user)
        },
    )
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Login {
    Password { username: String, password: String },
    Local { token: String },
}

pub(super) async fn login(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Extension(ip): Extension<IpAddr>,
    Json(login): Json<Login>,
) -> Reply {
    if s.user.is_some() {
        return Err(Status::CONFLICT);
    }
    let started = Instant::now();
    web.attempts
        .lock()
        .expect("login attempts")
        .attempt(ip, started)?;
    let result = match login {
        Login::Local { token } => {
            let local = web.clone();
            web.write(s, move |tx| {
                let mut once = local.once.lock().expect("one-time link");
                if !ip.to_canonical().is_loopback()
                    || !once.as_ref().is_some_and(|t| {
                        t.expires > Instant::now() && t.digest == blake3::hash(token.as_bytes())
                    })
                {
                    return Ok(Err(Status::UNAUTHORIZED));
                }
                let id = tx.query_row(
                    "SELECT account_id FROM accounts WHERE role='admin' AND NOT disabled",
                    [],
                    |r| r.get(0),
                )?;
                once.take();
                Ok(Ok(Action::Rotate(Some(id))))
            })
            .await
        }
        Login::Password { username, password } => {
            let (id, hash) = web
                .app
                .query(move |db| {
                    Ok(db
                        .query_row(
                            "SELECT account_id,password_hash FROM accounts
                     WHERE username=? AND NOT disabled AND password_hash IS NOT NULL",
                            [username],
                            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()?)
                })
                .await
                .map_err(http::failure)?
                .ok_or(Status::UNAUTHORIZED)?;
            accounts::verify(&web.app, password, hash.clone()).await?;
            web.write(s, move |tx| {
                let valid = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM accounts
                     WHERE account_id=? AND password_hash=? AND NOT disabled)",
                    params![id, hash],
                    |r| r.get::<_, bool>(0),
                )?;
                Ok(if valid {
                    Ok(Action::Rotate(Some(id)))
                } else {
                    Err(Status::UNAUTHORIZED)
                })
            })
            .await
        }
    };
    if result.is_ok() {
        // A proxy can share one source address across many successful users.
        web.attempts
            .lock()
            .expect("login attempts")
            .succeeded(ip, started);
    }
    result
}

pub(super) async fn logout(State(web): State<Arc<Web>>, Extension(s): Extension<Session>) -> Reply {
    web.write(s, |_| Ok(Ok(Action::Rotate(None)))).await
}
