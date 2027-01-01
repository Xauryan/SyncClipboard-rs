//! Shared Win32 / GTK panel flow. The toolkit owns the actual controls and
//! copies the values back before dispatch. One worker serializes mutations and
//! polls, so network round trips never run inside a native event callback.
use super::{ControlRequest as R, ControlResponse as Reply, *};
use sc_ipc::asynchronous::tokio::{net::TcpStream, runtime::Builder, sync::mpsc, time::timeout};
use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod presentation;
pub use presentation::*;

pub const FILTERS: [&str; 8] = [
    "全部",
    "文本",
    "图片",
    "文件",
    "链接",
    "星标",
    "回收站",
    "置顶",
];
pub fn filter(index: usize) -> HistoryFilter {
    HistoryFilter {
        kind: match index {
            1 => Some(HistoryKind::Text),
            2 => Some(HistoryKind::Image),
            3 => Some(HistoryKind::File),
            _ => None,
        },
        link_only: index == 4,
        starred: (index == 5).then_some(true),
        deleted: index == 6,
        pinned: (index == 7).then_some(true),
        ..Default::default()
    }
}

pub const PURGE_WARNING: &str =
    "永久删除所有勾选的记录？其他设备也会收到删除通知，此操作无法撤销。";

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Page {
    #[default]
    History,
    Onboarding,
    Create,
    Join,
    Invite,
    Settings,
    Service,
    Devices,
    Policy,
    Vault,
}

impl Page {
    pub fn launch(arg: &str) -> Self {
        match arg {
            "--onboarding" => Self::Onboarding,
            "--settings" => Self::Settings,
            "--add-device" => Self::Invite,
            _ => Self::History,
        }
    }
    fn resolve(self, state: SessionState) -> Self {
        use Page::*;
        use SessionState::*;
        match (self, state) {
            (Settings | Service, _) | (Create | Join, Unpaired | PlainReady) => self,
            (_, Unpaired) => Onboarding,
            (_, VaultLocked | VaultPendingApproval) => Vault,
            (Onboarding | Create | Join, _) => History,
            _ => self,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Encrypted,
    Lan,
    Endpoint,
    Uri,
    Address,
    Admin,
    Password,
    Remember,
    NewPassword,
    Recovery,
    Login,
    Zoom,
    Files,
    MaxBytes,
    Dirs,
    AutoPaste,
    Mdns,
    Builtin,
    Retain,
    MaxItems,
    RetentionDays,
    TrashDays,
    ProtectStar,
    ProtectPin,
}
impl Field {
    pub fn secret(self) -> bool {
        matches!(
            self,
            Self::Password | Self::NewPassword | Self::Recovery | Self::Uri
        )
    }
}

#[derive(Clone, Copy)]
pub enum Command {
    Go(Page),
    Create,
    Join,
    Discover,
    TestEndpoint,
    Address(usize),
    Issue,
    Copy,
    Cancel,
    Zoom,
    Save,
    Service,
    Pause,
    Revoke(usize),
    Policy,
    Unlock,
    Lock,
    Approve(usize),
    Rotate,
    ChangePassphrase,
    Keystore,
    Code,
    Recover,
}

pub enum Element {
    Heading(String),
    Section(String),
    Hint(String),
    PrimaryButton(String, Command),
    DangerButton(String, Command),
    Banner(String, Option<Command>),
    Input(Field, &'static str, String),
    Check(Field, &'static str, bool),
    Button(String, Command),
    Qr(QrMatrix),
    Code(SecretText),
}

#[derive(Default)]
pub struct Screen {
    pub page: Page,
    pub elements: Vec<Element>,
    pub config: Config,
    pub runtime: RuntimeStatus,
    invitation: Option<Invitation>,
    devices: Vec<DeviceInfo>,
    policy: Option<SpacePolicy>,
    addresses: Vec<String>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn selected_uri(uri: &str, address: &str) -> io::Result<String> {
    if uri.is_empty() {
        return Err(io::Error::other("请粘贴管理员发来的一次性邀请码"));
    }
    if address.is_empty() {
        return Ok(uri.to_owned());
    }
    // Only substitute the transport address. scd still authenticates the
    // original invitation's TLS pin, space, token and admin signing identity.
    if address.contains('&') {
        return Err(io::Error::other("地址格式错误"));
    }
    let (prefix, tail) = uri
        .split_once("&ep=")
        .ok_or_else(|| io::Error::other("邀请码缺少地址"))?;
    let suffix = tail.find('&').map_or("", |i| &tail[i..]);
    Ok(format!("{prefix}&ep={address}{suffix}"))
}

impl Screen {
    fn note(&mut self, text: impl Into<String>) {
        self.elements.push(Element::Hint(text.into()));
    }
    fn heading(&mut self, title: &str) {
        self.elements.push(Element::Heading(title.into()));
    }
    fn section(&mut self, title: &str) {
        self.elements.push(Element::Section(title.into()));
    }
    fn primary(&mut self, title: &str, cmd: Command) {
        self.elements
            .push(Element::PrimaryButton(title.into(), cmd));
    }
    fn danger(&mut self, title: &str, cmd: Command) {
        self.elements.push(Element::DangerButton(title.into(), cmd));
    }
    fn button(&mut self, title: impl Into<String>, action: Command) {
        self.elements.push(Element::Button(title.into(), action));
    }
    fn check(&mut self, field: Field, title: &'static str, on: bool) {
        self.elements.push(Element::Check(field, title, on));
    }
    fn input(&mut self, field: Field, title: &'static str, value: impl Into<String>) {
        self.elements
            .push(Element::Input(field, title, value.into()));
    }
    fn text(&self, field: Field) -> &str {
        self.elements
            .iter()
            .find_map(|e| match e {
                Element::Input(f, _, v) if *f == field => Some(v.as_str()),
                _ => None,
            })
            .unwrap_or_default()
    }
    fn checked(&self, field: Field) -> bool {
        self.elements
            .iter()
            .any(|e| matches!(e, Element::Check(f, _, true) if *f == field))
    }
    fn number(&self, field: Field) -> io::Result<u64> {
        self.text(field)
            .trim()
            .parse()
            .map_err(|_| io::Error::other("请填写有效的非负整数"))
    }
    fn zoom(&self) -> io::Result<u16> {
        u16::try_from(self.number(Field::Zoom)?)
            .ok()
            .filter(|z| (50..=200).contains(z))
            .ok_or_else(|| io::Error::other("缩放范围为 50%–200%"))
    }
    fn policy_limit(&self, field: Field) -> io::Result<u32> {
        u32::try_from(self.number(field)?).map_err(|_| io::Error::other("保留策略数值过大"))
    }
    fn password(&mut self, remember: bool) {
        self.input(Field::Password, "本机口令", "");
        self.check(Field::Remember, "本机免密解锁", remember);
    }
    fn service(&mut self) {
        self.check(
            Field::Lan,
            "允许同一 Wi-Fi 下的设备连接",
            self.config.listen_mode == ListenMode::Lan,
        );
        self.input(
            Field::Endpoint,
            "服务器地址（如 192.168.1.10:8765，留空自动获取）",
            if self.page == Page::Create {
                String::new()
            } else {
                self.config.endpoint.clone().unwrap_or_default()
            },
        );
    }
    fn build(&mut self, extra: Option<Reply>) -> io::Result<()> {
        use Field::*;
        use Page::*;
        match (self.page, extra) {
            (History, _) => (),
            (Onboarding, _) => {
                self.heading("欢迎使用 SyncClipboard");
                self.section("第一台设备");
                self.note("无需额外服务器，手机可直接扫码连接。");
                self.primary("在这台电脑建立同步", Command::Go(Create));
                self.section("已经在其他设备上使用");
                self.note("请在另一台设备上选择「添加设备」，然后粘贴邀请码。");
                self.button("加入已有设备", Command::Go(Join));
            }
            (Create, _) => {
                self.heading("在这台电脑建立同步");
                self.note("仅在可信的家庭或办公网络中开启连接，传输全程加密。");
                self.service();
                if self.runtime.state == SessionState::PlainReady {
                    self.note("即将建立独立加密空间，原标准空间的数据不会迁入。");
                } else {
                    self.note("推荐标准同步，支持文件夹和快捷指令。端到端加密仅本人的设备可解密，暂不支持文件夹、快捷指令或多管理员。创建后无法切换。");
                    self.check(Encrypted, "端到端加密（管理员须保管口令）", false);
                }
                self.password(self.config.e2ee_remember_keystore);
                self.primary("建立同步", Command::Create);
                self.button("返回", Command::Go(Onboarding));
            }
            (Join, _) => {
                self.heading("加入已有设备");
                self.note("在另一台设备上选择「添加设备」。新版邀请会自动识别加密方式。");
                self.input(Uri, "粘贴一次性邀请码", "");
                self.input(Address, "服务器地址（留空使用邀请中的地址）", "");
                self.button("发现附近的电脑", Command::Discover);
                if self.runtime.state != SessionState::PlainReady {
                    self.check(Encrypted, "旧版邀请选项 · 加入加密空间", false);
                }
                self.input(Admin, "旧版邀请的管理员公钥", "");
                self.password(self.config.e2ee_remember_keystore);
                self.primary("加入", Command::Join);
                self.button("返回", Command::Go(Onboarding));
            }
            (Invite, _) => {
                self.heading("添加设备");
                self.note("邀请码只能使用一次，5 分钟内有效。请勿分享给他人。");
                if self.config.builtin_server && self.config.listen_mode == ListenMode::Loopback {
                    self.elements.push(Element::Banner(
                        "当前仅本机可用 · 前往设置允许同一 Wi-Fi 下的设备连接".into(),
                        Some(Command::Go(Service)),
                    ));
                }
                self.input(
                    Endpoint,
                    "邀请地址（留空自动获取）",
                    self.runtime.endpoint.clone().unwrap_or_default(),
                );
                self.primary("生成一次性邀请", Command::Issue);
            }
            (Settings, _) => {
                self.heading("同步控制");
                self.button(
                    if self.runtime.paused {
                        "恢复同步"
                    } else {
                        "暂停同步"
                    },
                    Command::Pause,
                );
                self.button("服务与网络", Command::Go(Service));
                if self.runtime.state != SessionState::Unpaired {
                    self.button("管理设备", Command::Go(Devices));
                    self.button("空间保留策略", Command::Go(Policy));
                    if self.runtime.state == SessionState::PlainReady {
                        self.button("创建独立加密空间", Command::Go(Create));
                        self.button("加入加密空间", Command::Go(Join));
                    } else {
                        self.button("加密空间与恢复", Command::Go(Vault));
                    }
                }
                self.section("外观与启动");
                self.input(
                    Zoom,
                    "界面缩放（50%–200%）",
                    self.config.ui_zoom_percent.to_string(),
                );
                self.button("应用缩放", Command::Zoom);
                self.check(Login, "登录系统时自动启动", self.config.auto_start);
                self.section("文件与剪贴板");
                self.check(Files, "自动同步剪贴板文件", self.config.file_sync_enabled);
                self.input(
                    MaxBytes,
                    "单个文件上限（MiB）",
                    mib(self.config.file_sync_max_bytes),
                );
                if !self.runtime.encrypted {
                    self.check(
                        Dirs,
                        "同时同步文件夹（需开启文件同步）",
                        self.config.dir_sync_enabled,
                    );
                }
                self.check(
                    AutoPaste,
                    "点击历史记录后自动粘贴（系统支持时）",
                    self.config.auto_paste_enabled,
                );
                self.check(
                    Mdns,
                    "允许同一 Wi-Fi 下的设备发现这台电脑",
                    self.config.lan_mdns_enabled,
                );
                self.primary("保存常规设置", Command::Save);
            }
            (Service, _) => {
                self.heading("服务与网络");
                self.note("局域网访问仅适用于受信任的网络。关闭内置服务将停止本机监听。");
                self.check(
                    Builtin,
                    "在这台电脑提供同步服务",
                    self.config.builtin_server,
                );
                self.service();
                self.button("测试连接", Command::TestEndpoint);
                self.primary("保存服务设置", Command::Service);
                self.button("返回设置", Command::Go(Settings));
            }
            (Devices, Some(Reply::Devices(devices))) => {
                self.note("设备管理 · 服务器未提供其他设备的实时在线状态。");
                for (i, d) in devices.iter().enumerate() {
                    let state = if d.revoked_at_ms.is_some() {
                        "已吊销"
                    } else if d.current && self.runtime.online {
                        "本机在线"
                    } else if d.current {
                        "本机离线"
                    } else if d.approved {
                        "已授权"
                    } else {
                        "待审批"
                    };
                    self.note(format!(
                        "{} · {state}{}\n{}",
                        d.name,
                        if d.admin { " · 管理员" } else { "" },
                        d.device_id
                    ));
                    if !d.current && d.revoked_at_ms.is_none() {
                        self.danger("吊销此设备", Command::Revoke(i));
                    }
                }
                self.devices = devices;
                self.button("刷新设备", Command::Go(Devices));
            }
            (Policy, Some(Reply::Policy(p))) => {
                self.policy = Some(p);
                self.check(Retain, "启用自动清理", p.enabled);
                self.input(MaxItems, "最多保留条数", p.max_items.to_string());
                self.input(RetentionDays, "历史保留天数", p.retention_days.to_string());
                self.input(TrashDays, "回收站保留天数", p.trash_days.to_string());
                self.check(ProtectStar, "保护星标", p.protect_starred);
                self.check(ProtectPin, "保护置顶", p.protect_pinned);
                self.primary("保存保留策略", Command::Policy);
            }
            (Vault, Some(Reply::Vault(v))) => {
                self.note(format!(
                    "加密空间 · {} · {}",
                    if v.key_epoch == 0 {
                        "等待完成密钥初始化".into()
                    } else {
                        format!("加密密钥版本 #{}", v.key_epoch)
                    },
                    if v.unlocked { "已解锁" } else { "已锁定" }
                ));
                if self.runtime.state == SessionState::VaultPendingApproval {
                    self.note("请在管理员设备上核对设备标识并批准此设备。");
                    self.button("刷新审批状态", Command::Go(History));
                }
                if v.sole_admin {
                    self.note("你是唯一管理员。即使开启免密解锁，也请保留已验证的口令。");
                }
                if v.admin && v.unlocked {
                    for (i, d) in v.pending_devices.iter().enumerate() {
                        self.note(format!("核对待审批设备 · {}\n{}", d.name, d.device_id));
                        self.button("批准此设备", Command::Approve(i));
                    }
                    self.devices = v.pending_devices;
                    self.danger("轮换空间密钥", Command::Rotate);
                }
                if !v.keystore_available {
                    self.note("本机免密解锁不可用，请使用口令。");
                }
                self.input(Password, "当前本机口令", "");
                if v.keystore_available || v.has_os_slot {
                    self.check(
                        Remember,
                        "本机免密解锁",
                        v.has_os_slot && (v.unlocked || self.config.e2ee_remember_keystore),
                    );
                }
                if v.unlocked {
                    self.button("锁定加密空间", Command::Lock);
                    if v.keystore_available || v.has_os_slot {
                        self.button("更新免密解锁设置", Command::Keystore);
                    }
                    self.input(NewPassword, "新口令", "");
                    self.button("修改本机口令", Command::ChangePassphrase);
                } else {
                    self.primary("解锁", Command::Unlock);
                }
                self.note(
                    "请离线保管安全恢复码。忘记口令时可用它找回历史内容，但无法恢复管理员身份。",
                );
                if v.unlocked {
                    self.button("查看安全恢复码", Command::Code);
                }
                self.input(Recovery, "输入安全恢复码", "");
                self.button("恢复历史内容", Command::Recover);
            }
            _ => return Err(io::Error::other("后台服务返回了意外的管理数据")),
        }
        Ok(())
    }

    pub fn confirmation(&self, cmd: Command) -> Option<&'static str> {
        match cmd {
            Command::Go(page)
                if self.page == Page::Service
                    && page != Page::Service
                    && (self.checked(Field::Builtin) != self.config.builtin_server
                        || self.checked(Field::Lan)
                            != (self.config.listen_mode == ListenMode::Lan)
                        || compact(self.text(Field::Endpoint))
                            != self.config.endpoint.as_deref().unwrap_or_default()) =>
            {
                Some("服务设置尚未保存，离开会丢失修改。继续？")
            }
            Command::Go(Page::Create | Page::Join)
                if self.runtime.state == SessionState::PlainReady =>
            {
                Some(
                    "成功后本机会停止同步标准空间并切入独立加密空间。原数据保留，界面暂不支持切回。继续？",
                )
            }
            Command::Service if !self.checked(Field::Builtin) => None,
            Command::Create | Command::Service if self.checked(Field::Lan) => Some(
                "开启后，同一网络内的设备可以连接这台电脑。公共或未知网络中的其他人也能尝试连接。确认当前网络可信并继续？",
            ),
            Command::Revoke(_) => Some("吊销后此设备将无法继续同步，是否继续？"),
            Command::Rotate => Some("确认轮换空间密钥？"),
            Command::Policy if self.checked(Field::Retain) => {
                Some("启用清理后，过期内容可能被永久删除。确认保存？")
            }
            Command::Code => Some("恢复码可以解密内容。请确认无人旁观。"),
            _ => None,
        }
    }

    fn work(&self, cmd: Command) -> io::Result<Work> {
        use Command::*;
        use Field::*;
        let optional = |s: &str| (!s.is_empty()).then(|| s.to_string());
        let endpoint = optional(&compact(self.text(Endpoint)));
        let listen_mode = if self.checked(Lan) {
            ListenMode::Lan
        } else {
            ListenMode::Loopback
        };
        let mode = self.disclosure();
        let encrypted = mode.encrypted;
        let remember_keystore = self.checked(Remember);
        let passphrase = optional(self.text(Password)).map(SecretText);
        let mut target = Some(self.page);
        let request = match cmd {
            Go(page) => return Ok(Work::open(page)),
            Create => {
                target = Some(Page::Invite);
                if encrypted {
                    if passphrase.is_none() {
                        return Err(io::Error::other("唯一管理员必须设置本机口令"));
                    }
                    R::VaultCreate {
                        uri: None,
                        listen_mode,
                        endpoint,
                        passphrase,
                        remember_keystore,
                    }
                } else {
                    R::ConfigureBuiltin {
                        enabled: true,
                        listen_mode,
                        endpoint,
                    }
                }
            }
            Join => {
                let uri = selected_uri(
                    &compact(self.text(Uri)),
                    &compact(self.text(Field::Address)),
                )?;
                if self.runtime.state == SessionState::PlainReady && !encrypted {
                    return Err(io::Error::other("请使用加密空间的邀请码"));
                }
                target = Some(Page::History);
                if encrypted {
                    R::VaultJoin {
                        uri: SecretText(uri),
                        admin_signing_hex: if mode.legacy {
                            optional(&compact(self.text(Admin)))
                        } else {
                            None
                        },
                        passphrase,
                        remember_keystore,
                    }
                } else {
                    R::Pair(uri)
                }
            }
            TestEndpoint => return Err(io::Error::other("请在服务设置中测试连接")),
            Discover => {
                target = None;
                R::DiscoverLan
            }
            Command::Address(_) => return Err(io::Error::other("请先选择服务地址")),
            Issue => {
                target = None;
                R::IssueInvitation(IssueInvitation {
                    endpoint: endpoint.unwrap_or_default(),
                    ttl_secs: 300,
                    alt: vec![],
                })
            }
            Copy | Cancel => {
                let invitation = self
                    .invitation
                    .as_ref()
                    .ok_or_else(|| io::Error::other("邀请已失效"))?;
                if matches!(cmd, Copy) {
                    target = None;
                    R::CopyInvitation(invitation.uri.clone())
                } else {
                    R::RevokeInvitation(invitation.invitation_id.clone())
                }
            }
            Pause => {
                if self.runtime.paused {
                    R::Resume
                } else {
                    R::Pause(i64::MAX)
                }
            }
            Command::Zoom => {
                target = None;
                R::SetZoom(self.zoom()?)
            }
            Save => {
                let mut c = self.config.clone();
                c.auto_start = self.checked(Login);
                c.file_sync_enabled = self.checked(Files);
                c.file_sync_max_bytes = bytes(self.text(MaxBytes))?;
                c.dir_sync_enabled = self.checked(Dirs);
                c.auto_paste_enabled = self.checked(AutoPaste);
                c.lan_mdns_enabled = self.checked(Mdns);
                c.ui_zoom_percent = self.zoom()?;
                c.validate()?;
                R::SetConfig(c)
            }
            Service => R::ConfigureBuiltin {
                enabled: self.checked(Builtin),
                listen_mode,
                endpoint,
            },
            Revoke(i) => R::RevokeDevice(self.devices[i].device_id.clone()),
            Policy => R::SetPolicy(SpacePolicy {
                enabled: self.checked(Retain),
                max_items: self.policy_limit(MaxItems)?,
                retention_days: self.policy_limit(RetentionDays)?,
                trash_days: self.policy_limit(TrashDays)?,
                protect_starred: self.checked(ProtectStar),
                protect_pinned: self.checked(ProtectPin),
                policy_rev: self
                    .policy
                    .ok_or_else(|| io::Error::other("请刷新策略"))?
                    .policy_rev,
            }),
            Lock => R::LockVault,
            Unlock => {
                target = Some(Page::History);
                R::VaultUnlock {
                    passphrase,
                    remember_keystore,
                }
            }
            Approve(i) => R::VaultApprove(self.devices[i].device_id.clone()),
            Rotate => R::VaultRotate,
            ChangePassphrase => R::VaultChangePassphrase {
                current: passphrase,
                next: SecretText(
                    optional(self.text(NewPassword))
                        .ok_or_else(|| io::Error::other("请填写新口令"))?,
                ),
            },
            Keystore => R::VaultSetKeystore {
                enabled: remember_keystore,
                passphrase,
            },
            Code => {
                target = None;
                R::VaultRecoveryCode
            }
            Recover => R::VaultRecover {
                code: SecretText(self.text(Recovery).trim().into()),
                passphrase,
                remember_keystore,
            },
        };
        Ok(Work {
            request: Some(request),
            target,
        })
    }

    fn reply(&mut self, reply: ControlReply) -> io::Result<&'static str> {
        match reply.response {
            Reply::LanServices(services) => {
                self.addresses.clear();
                self.elements
                    .retain(|e| !matches!(e, Element::Button(_, Command::Address(_))));
                for service in services {
                    for ip in service.addresses {
                        // DiscoverLan returns numeric A / AAAA records. The
                        // daemon validates the selected authority when pairing.
                        let port = service.port;
                        let ep = if ip.contains(':') {
                            format!("[{ip}]:{port}")
                        } else {
                            format!("{ip}:{port}")
                        };
                        self.button(format!("使用 {ep}"), Command::Address(self.addresses.len()));
                        self.addresses.push(ep);
                    }
                }
                return Ok(if self.addresses.is_empty() {
                    "未发现可用地址，可直接粘贴邀请码"
                } else {
                    "请在下方选择地址，核对后再加入"
                });
            }
            Reply::Invitation(invite) => {
                let qr = reply.qr.ok_or_else(|| io::Error::other("二维码生成失败"))?;
                self.elements.clear();
                self.note("用新设备扫码，或复制一次性邀请码。请勿公开分享。");
                self.elements.push(Element::Qr(qr));
                self.primary("复制邀请码", Command::Copy);
                self.danger("撤销邀请", Command::Cancel);
                self.invitation = Some(invite);
                return Ok("等待新设备扫码…");
            }
            Reply::InvitationStatus(s) => {
                let message = if s.consumed_at_ms.is_some() {
                    "邀请已使用"
                } else if s.revoked_at_ms.is_some() {
                    "邀请已撤销"
                } else if now_ms() >= s.expires_at_ms {
                    "邀请已过期"
                } else {
                    return Ok("");
                };
                self.invitation = None;
                self.elements.clear();
                self.note(message);
                self.button("生成新邀请", Command::Go(Page::Invite));
                self.button("管理设备", Command::Go(Page::Devices));
                return Ok(message);
            }
            Reply::RecoveryCode(code) => {
                self.elements.clear();
                self.note("安全恢复码 · 请抄写并离线保存，无法用于找回管理员身份。");
                self.elements.push(Element::Code(code));
                self.button("隐藏恢复码", Command::Go(Page::Vault));
            }
            Reply::Ok => return Ok("已复制邀请码 · 不进历史"),
            _ => return Err(io::Error::other("后台服务返回了意外的响应")),
        }
        Ok("操作完成")
    }
}

struct Work {
    request: Option<R>,
    target: Option<Page>,
}
enum Job {
    Control(Work),
    Probe(String),
}

// Validate the unmodified draft before any resolver sees it. In particular,
// a v1 invitation can end with a perfectly valid address and port.
fn valid_probe_endpoint(endpoint: &str) -> bool {
    let Some((host, port)) = endpoint.rsplit_once(':') else {
        return false;
    };
    if !port.bytes().all(|b| b.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|n| n != 0) {
        return false;
    }
    if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return ip.parse::<std::net::Ipv6Addr>().is_ok();
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return host.parse::<std::net::Ipv4Addr>().is_ok();
    }
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

async fn probe(endpoint: &str) -> io::Result<Duration> {
    if !valid_probe_endpoint(endpoint) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请填写服务器地址和端口，如 192.168.1.10:8765",
        ));
    }
    // DNS and all address attempts share one deadline on the control runtime.
    let start = Instant::now();
    timeout(Duration::from_secs(3), TcpStream::connect(endpoint))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "连接超时，请检查网络或防火墙"))?
        .map_err(|_| io::Error::other("无法连接，请检查地址和端口，确认服务已启动"))?;
    Ok(start.elapsed())
}

enum Update {
    Probe(String, io::Result<Duration>),
    Zoom(u16),
    Screen(Box<Screen>),
    Reply(ControlReply),
}

impl Work {
    fn open(page: Page) -> Self {
        Self {
            request: None,
            target: Some(page),
        }
    }
    fn execute(self, send: &mut impl FnMut(R) -> io::Result<ControlReply>) -> io::Result<Update> {
        if let Some(mut request) = self.request {
            if let R::SetConfig(c) = &mut request {
                // A tray pause or a concurrent key-store change must not be
                // reverted by an unrelated form that was left open.
                let Reply::Config(latest) = send(R::GetConfig)?.response else {
                    return Err(io::Error::other("缺少设置"));
                };
                *c = Config {
                    auto_start: c.auto_start,
                    file_sync_enabled: c.file_sync_enabled,
                    dir_sync_enabled: c.dir_sync_enabled,
                    file_sync_max_bytes: c.file_sync_max_bytes,
                    ui_zoom_percent: c.ui_zoom_percent,
                    auto_paste_enabled: c.auto_paste_enabled,
                    lan_mdns_enabled: c.lan_mdns_enabled,
                    ..latest
                };
            }
            if matches!(request, R::InvitationStatus(_)) {
                let reply = send(R::Runtime)?;
                if matches!(&reply.response, Reply::Runtime(status) if status.state == SessionState::VaultLocked)
                {
                    return Ok(Update::Reply(reply));
                }
            }
            // Pause changes only runtime state. Replacing the whole settings
            // screen would discard unsaved preferences on the same page.
            if matches!(request, R::Pause(_) | R::Resume) {
                send(request)?;
                return Ok(Update::Reply(send(R::Runtime)?));
            }
            if let R::SetZoom(zoom) = request {
                let Reply::Ok = send(R::SetZoom(zoom))?.response else {
                    return Err(io::Error::other("后台服务未确认缩放设置"));
                };
                return Ok(Update::Zoom(zoom));
            }
            let reply = send(request)?;
            if self.target.is_none() {
                return Ok(Update::Reply(reply));
            }
        }
        let Reply::Runtime(runtime) = send(R::Runtime)?.response else {
            return Err(io::Error::other("缺少运行状态"));
        };
        let Reply::Config(config) = send(R::GetConfig)?.response else {
            return Err(io::Error::other("缺少设置"));
        };
        let page = self.target.unwrap_or_default().resolve(runtime.state);
        let data = match page {
            Page::Devices => Some(send(R::Devices)?.response),
            Page::Policy => Some(send(R::GetPolicy)?.response),
            Page::Vault => Some(send(R::VaultInfo)?.response),
            _ => None,
        };
        let mut screen = Box::new(Screen {
            page,
            config,
            runtime,
            ..Default::default()
        });
        screen.build(data)?;
        Ok(Update::Screen(screen))
    }
}

#[derive(PartialEq, Eq)]
enum Flight {
    Idle,
    Poll,
    User,
}

pub struct Desktop {
    pub screen: Box<Screen>,
    pub toast: Option<Toast>,
    pub session: Option<Session>,
    tx: mpsc::UnboundedSender<Job>,
    result: Arc<Mutex<Option<io::Result<Update>>>>,
    worker: std::thread::JoinHandle<()>,
    home: std::path::PathBuf,
    flight: Flight,
    next: Option<Command>,
    poll_at: Instant,
}

impl Desktop {
    pub fn new(page: Page) -> io::Result<Self> {
        Self::connect_with(sc_ipc::home()?, page, true)
    }

    /// Attach to an explicit endpoint without launching the user's service.
    pub fn connect(home: std::path::PathBuf, page: Page) -> io::Result<Self> {
        Self::connect_with(home, page, false)
    }

    fn connect_with(home: std::path::PathBuf, page: Page, launch: bool) -> io::Result<Self> {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let (tx, mut requests) = mpsc::unbounded_channel::<Job>();
        // There is never more than one request in flight. Share a single
        // result slot with the UI timer instead of a second unbounded queue.
        let result = Arc::new(Mutex::new(None));
        let slot = result.clone();
        let root = home.clone();
        let worker = std::thread::Builder::new()
            .name("sc-control".into())
            .spawn(move || {
                let mut startup_error = if launch {
                    ensure_daemon_at(&root, &runtime).err()
                } else {
                    None
                };
                while let Some(job) = requests.blocking_recv() {
                    let result = match startup_error.take() {
                        Some(e) => Err(io::Error::other(format!(
                            "无法启动 SyncClipboard 后台服务 · {e}"
                        ))),
                        None => match job {
                            Job::Probe(endpoint) => {
                                let result = runtime.block_on(probe(&endpoint));
                                Ok(Update::Probe(endpoint, result))
                            }
                            Job::Control(work) => {
                                work.execute(&mut |req| runtime.block_on(control(&root, req)))
                            }
                        },
                    };
                    *slot.lock().expect("control result") = Some(result);
                }
            })?;
        let mut desktop = Self {
            screen: Box::default(),
            toast: None,
            session: None,
            tx,
            result,
            worker,
            home,
            flight: Flight::Idle,
            next: None,
            poll_at: Instant::now(),
        };
        desktop.open(page);
        Ok(desktop)
    }

    pub fn open(&mut self, page: Page) {
        if self.flight != Flight::Idle {
            self.next = Some(Command::Go(page));
        } else {
            self.start(Work::open(page), Flight::User);
        }
    }
    pub fn busy(&self) -> bool {
        self.flight == Flight::User
    }

    fn start(&mut self, work: Work, flight: Flight) {
        self.submit(Job::Control(work), flight);
    }

    pub fn notify(&mut self, kind: Notice, text: impl Into<String>) {
        self.toast = Some(Toast {
            kind,
            text: text.into(),
            expires: Instant::now() + TOAST_DURATION,
        });
    }

    fn feedback(&mut self, kind: Notice, text: String) -> bool {
        let inline = matches!(
            self.screen.page,
            Page::Service | Page::Join | Page::Create | Page::Settings | Page::Policy | Page::Vault
        );
        if inline {
            self.screen
                .elements
                .retain(|e| !matches!(e, Element::Banner(_, None)));
            self.screen
                .elements
                .insert(0, Element::Banner(text.clone(), None));
        }
        self.notify(kind, text);
        inline
    }

    fn submit(&mut self, work: Job, flight: Flight) {
        if self.tx.send(work).is_ok() {
            self.flight = flight;
        } else {
            self.notify(Notice::Error, "后台控制线程已停止");
        }
    }

    /// Returns true if the native form must be rebuilt immediately.
    pub fn run(&mut self, cmd: Command) -> bool {
        if let Command::Go(page) = cmd {
            self.open(page);
        } else if self.flight == Flight::Poll {
            // A click during an invitation/runtime poll still belongs to this
            // form, unless the poll invalidates it (consumption, lock, etc.).
            self.next = Some(cmd);
        } else if self.busy() {
            self.notify(Notice::Info, "正在处理，请稍后重试");
        } else if matches!(cmd, Command::TestEndpoint) {
            self.toast = None;
            let endpoint = self.screen.text(Field::Endpoint).to_owned();
            self.submit(Job::Probe(endpoint), Flight::User);
        } else if let Command::Address(i) = cmd {
            for e in &mut self.screen.elements {
                if let Element::Input(Field::Address, _, value) = e {
                    value.clone_from(&self.screen.addresses[i]);
                }
            }
            return true;
        } else {
            match self.screen.work(cmd) {
                Ok(job) => {
                    self.toast = None;
                    self.start(job, Flight::User);
                }
                Err(e) => return self.feedback(Notice::Error, e.to_string()),
            }
        }
        false
    }

    pub fn tick(&mut self) -> bool {
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.expires <= Instant::now())
        {
            self.toast = None;
        }
        if self.worker.is_finished() {
            let message = "后台控制线程已停止";
            if self.screen.runtime.error.as_deref() != Some(message) {
                self.screen.runtime.error = Some(message.into());
                self.notify(Notice::Error, message);
            }
            return false;
        }
        // Leave an initial connection error visible until the user retries.
        if self.flight == Flight::Idle
            && (self.session.is_some() || self.screen.page != Page::History)
            && Instant::now() >= self.poll_at
        {
            self.poll_at = Instant::now() + Duration::from_secs(2);
            let request = if let Some(i) = &self.screen.invitation {
                R::InvitationStatus(i.invitation_id.clone())
            } else {
                R::Runtime
            };
            self.start(
                Work {
                    request: Some(request),
                    target: None,
                },
                Flight::Poll,
            );
        }
        let result = self.result.lock().expect("control result").take();
        if let Some(result) = result {
            let user = self.flight == Flight::User;
            self.flight = Flight::Idle;
            self.poll_at = Instant::now() + Duration::from_secs(2);
            let changed = match result.and_then(|u| self.update(u)) {
                Ok(changed) => changed,
                Err(e) => {
                    if user {
                        self.feedback(Notice::Error, e.to_string())
                    } else {
                        if self.screen.runtime.error.as_deref() != Some(&e.to_string()) {
                            self.notify(Notice::Error, e.to_string());
                        }
                        self.screen.runtime.error = Some(e.to_string());
                        false
                    }
                }
            };
            if let Some(cmd) = self.next.take()
                && (!changed || matches!(cmd, Command::Go(_)))
            {
                return self.run(cmd) || changed;
            }
            changed
        } else {
            false
        }
    }

    fn update(&mut self, update: Update) -> io::Result<bool> {
        match update {
            Update::Probe(endpoint, result) => {
                if self.screen.page != Page::Service
                    || self.screen.text(Field::Endpoint) != endpoint
                {
                    return Ok(false);
                }
                let elapsed = result?;
                return Ok(self.feedback(
                    Notice::Info,
                    format!("地址已连通 · {} ms（尚未验证身份）", elapsed.as_millis()),
                ));
            }
            Update::Zoom(zoom) => {
                self.screen.config.ui_zoom_percent = zoom;
                self.notify(Notice::Info, "已应用缩放");
            }
            Update::Screen(screen) => {
                if self.screen.runtime.state != screen.runtime.state {
                    self.session = None;
                }
                if matches!(
                    screen.runtime.state,
                    SessionState::PlainReady | SessionState::VaultReady
                ) {
                    if self.session.is_none() {
                        self.session = Some(Session::open(self.home.clone(), default_ttl())?);
                    }
                } else {
                    self.session = None;
                }
                if let Some(error) = &screen.runtime.error {
                    self.notify(Notice::Error, error);
                }
                self.screen = screen;
            }
            Update::Reply(ControlReply {
                response: Reply::Runtime(runtime),
                ..
            }) => {
                if runtime.state == self.screen.runtime.state {
                    let refresh = self.screen.page == Page::Settings
                        && self.screen.runtime.paused != runtime.paused;
                    if refresh {
                        for e in &mut self.screen.elements {
                            if let Element::Button(label, Command::Pause) = e {
                                *label = if runtime.paused {
                                    "恢复同步"
                                } else {
                                    "暂停同步"
                                }
                                .into();
                            }
                        }
                    }
                    if runtime.error != self.screen.runtime.error
                        && let Some(error) = &runtime.error
                    {
                        self.notify(Notice::Error, error);
                    }
                    self.screen.runtime = runtime;
                    return Ok(refresh);
                }
                self.session = None;
                self.screen.elements.clear();
                self.screen.invitation = None;
                self.screen.runtime = runtime;
                self.open(Page::History);
            }
            Update::Reply(reply) => {
                let copy = matches!(reply.response, Reply::Ok);
                let message = self.screen.reply(reply)?;
                if message.is_empty() {
                    return Ok(false);
                }
                self.notify(if copy { Notice::Copied } else { Notice::Info }, message);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_and_service_forms_hide_unneeded_inputs_and_protect_drafts() -> io::Result<()> {
        let mut screen = Screen {
            page: Page::Create,
            ..Default::default()
        };
        screen.build(None)?;
        let visible_password = |s: &Screen| {
            s.elements.iter().any(|e| {
                matches!(e, Element::Input(Field::Password, ..)) && s.disclosure().visible(e)
            })
        };
        assert!(!visible_password(&screen));
        for element in &mut screen.elements {
            if let Element::Check(Field::Encrypted, _, checked) = element {
                *checked = true;
            }
        }
        assert!(visible_password(&screen));
        let mut service = Screen {
            page: Page::Service,
            ..Default::default()
        };
        service.build(None)?;
        let leave = Command::Go(Page::Settings);
        assert!(service.confirmation(leave).is_none());
        for element in &mut service.elements {
            if let Element::Input(Field::Endpoint, _, value) = element {
                *value = " server.\nlocal:8765 ".into();
            }
        }
        assert!(service.confirmation(leave).is_some());
        let Some(R::ConfigureBuiltin { endpoint, .. }) = service.work(Command::Service)?.request
        else {
            panic!("missing settings")
        };
        assert_eq!(endpoint.as_deref(), Some("server.local:8765"));
        Ok(())
    }

    #[test]
    fn launch_routes_and_history_filters() {
        assert_eq!(Page::launch("--add-device"), Page::Invite);
        assert_eq!(Page::launch("--settings"), Page::Settings);
        assert_eq!(Page::launch("--onboarding"), Page::Onboarding);
        for arg in ["", "--history"] {
            assert_eq!(Page::launch(arg), Page::History);
            assert_eq!(
                Page::launch(arg).resolve(SessionState::Unpaired),
                Page::Onboarding
            );
            assert_eq!(
                Page::launch(arg).resolve(SessionState::VaultLocked),
                Page::Vault
            );
        }
        assert_eq!(filter(0), HistoryFilter::default());
        for (i, kind) in [HistoryKind::Text, HistoryKind::Image, HistoryKind::File]
            .into_iter()
            .enumerate()
        {
            assert_eq!(filter(i + 1).kind, Some(kind));
        }
        assert!(filter(4).link_only && filter(6).deleted);
        assert_eq!(filter(5).starred, Some(true));
        assert_eq!(filter(7).pinned, Some(true));
    }

    #[test]
    fn plain_modern_invites_ignore_old_encryption_controls() -> io::Result<()> {
        let mut screen = Screen {
            page: Page::Join,
            ..Default::default()
        };
        screen.build(None)?;
        let visible = |screen: &Screen, key| {
            screen.elements.iter().any(|e| {
                matches!(e, Element::Input(f, ..) if *f == key) && screen.disclosure().visible(e)
            })
        };
        assert!(!visible(&screen, Field::Password));
        for e in &mut screen.elements {
            if let Element::Check(Field::Encrypted, _, value) = e {
                *value = true;
            }
            if let Element::Input(Field::Admin, _, value) = e {
                *value = "old".into();
            }
        }
        assert!(visible(&screen, Field::Admin));
        for mode in ["encrypted", "plain"] {
            for e in &mut screen.elements {
                if let Element::Input(Field::Uri, _, value) = e {
                    *value = format!(" syncclip://pair?v=2&\nep=a:1&mode={mode} ");
                }
            }
            assert!(!visible(&screen, Field::Admin));
            assert_eq!(visible(&screen, Field::Password), mode == "encrypted");
            match screen.work(Command::Join)?.request {
                Some(R::Pair(uri)) => assert_eq!(uri, "syncclip://pair?v=2&ep=a:1&mode=plain"),
                Some(R::VaultJoin {
                    admin_signing_hex: None,
                    ..
                }) => assert_eq!(mode, "encrypted"),
                _ => panic!("wrong mode"),
            }
        }
        Ok(())
    }

    #[test]
    fn probe_only_connects_to_the_entered_address() -> io::Result<()> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let runtime = Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(probe(&listener.local_addr()?.to_string()))?;
        Ok(())
    }

    #[test]
    fn probe_deadline_includes_dns_and_frees_the_control_runtime() -> io::Result<()> {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()?;
        // Hold the only resolver worker. A hostname must time out while queued,
        // yet an IP-only connection must still work on the same runtime.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let blocker = runtime.spawn_blocking(move || {
            let _ = wait.recv_timeout(Duration::from_secs(8));
        });
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let host = format!("localhost:{}", address.port());
        let error = runtime
            .block_on(probe(&host))
            .expect_err("resolver blocked");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        runtime.block_on(probe(&address.to_string()))?;
        drop(release);
        runtime.block_on(blocker)?;
        Ok(())
    }

    #[test]
    fn probe_rejects_invitations_and_invalid_hosts_before_resolution() -> io::Result<()> {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        for invalid in [
            "syncclip://pair?v=1&sid=a&pin=b&tok=secret&ep=127.0.0.1:8765",
            "https://example.org:443",
            "name?x:1",
            "a&b:2",
            "tok=secret:3",
            "a/b:4",
            "a:b:5",
            "a%b:6",
            "name@host:7",
            "a_b:8",
            "-host:9",
            ".host:10",
            "a..b:11",
            "a.-b:12",
            "a-.b:13",
            "ho st:14",
            "a\nb:15",
            "中文:16",
            "127.0.0.256:17",
            "::1:80",
            "[host]:80",
            "[::1%1]:80",
            "[::1:80",
            "[[::1]]:80",
            "invalid",
            ":80",
            "host:",
            "host:0",
            "host:+1",
            "host:65536",
            "host:80 ",
        ] {
            assert!(!valid_probe_endpoint(invalid));
            assert_eq!(
                runtime
                    .block_on(probe(invalid))
                    .expect_err("invalid address")
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
        for valid in [
            "localhost:1",
            "PC-1.example.org:443",
            "127.0.0.1:8765",
            "[::1]:65535",
            "[::ffff:192.0.2.1]:99",
        ] {
            assert!(valid_probe_endpoint(valid));
        }
        Ok(())
    }

    #[test]
    fn discovery_only_changes_endpoint_and_never_pairs_alone() -> io::Result<()> {
        let uri = "syncclip://pair?v=2&ep=old:8765&pin=original&mode=encrypted&admin=key&tok=one";
        let mut screen = Screen {
            page: Page::Join,
            ..Default::default()
        };
        screen.input(Field::Address, "", "[::1]:8765");
        assert!(screen.work(Command::Join).is_err());
        screen.input(Field::Uri, "", uri);
        let Some(R::VaultJoin {
            uri: SecretText(actual),
            ..
        }) = screen.work(Command::Join)?.request
        else {
            panic!("encrypted invite")
        };
        assert_eq!(actual, uri.replace("old:", "[::1]:"));
        assert!(selected_uri(uri, "other:123&mode=plain").is_err());
        assert_eq!(selected_uri("v=1&ep=old:1", "new:2")?, "v=1&ep=new:2");
        Ok(())
    }

    #[test]
    fn local_creation_requires_lan_consent_and_admin_fallback() -> io::Result<()> {
        let mut screen = Screen::default();
        assert!(matches!(
            screen.work(Command::Create)?.request,
            Some(R::ConfigureBuiltin {
                enabled: true,
                listen_mode: ListenMode::Loopback,
                ..
            })
        ));
        screen.check(Field::Lan, "", true);
        assert!(screen.confirmation(Command::Create).is_some());
        screen.check(Field::Encrypted, "", true);
        assert!(screen.work(Command::Create).is_err());
        screen.input(Field::Password, "", "local passphrase");
        assert!(matches!(
            screen.work(Command::Create)?.request,
            Some(R::VaultCreate {
                listen_mode: ListenMode::Lan,
                passphrase: Some(_),
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn invitation_consumption_clears_secret_and_qr() -> io::Result<()> {
        let mut screen = Screen::default();
        screen.reply(ControlReply::new(Reply::Invitation(Invitation {
            invitation_id: "id".into(),
            expires_at_ms: i64::MAX,
            uri: "syncclip://pair?test".into(),
        }))?)?;
        assert!(matches!(
            screen.work(Command::Copy)?.request,
            Some(R::CopyInvitation(_))
        ));
        assert!(screen.elements.iter().any(|e| matches!(e, Element::Qr(_))));
        screen.reply(ControlReply::new(Reply::InvitationStatus(
            InvitationStatus {
                invitation_id: "id".into(),
                purpose: String::new(),
                issued_by: None,
                created_at_ms: 0,
                expires_at_ms: i64::MAX,
                consumed_at_ms: Some(10),
                revoked_at_ms: None,
            },
        ))?)?;
        assert!(screen.work(Command::Copy).is_err());
        assert!(!screen.elements.iter().any(|e| matches!(e, Element::Qr(_))));
        Ok(())
    }

    #[test]
    fn invitation_poll_stops_at_vault_lock() -> io::Result<()> {
        let poll = Work {
            request: Some(R::InvitationStatus("id".into())),
            target: None,
        };
        let update = poll.execute(&mut |r| {
            assert_eq!(r, R::Runtime);
            ControlReply::new(Reply::Runtime(RuntimeStatus {
                state: SessionState::VaultLocked,
                encrypted: true,
                ..Default::default()
            }))
        })?;
        assert!(matches!(
            update,
            Update::Reply(ControlReply {
                response: Reply::Runtime(_),
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn standard_profile_enters_a_separate_vault_by_explicit_choice() -> io::Result<()> {
        let mut screen = Screen {
            runtime: RuntimeStatus {
                state: SessionState::PlainReady,
                ..Default::default()
            },
            config: Config {
                endpoint: Some("old.example:1".into()),
                ..Default::default()
            },
            page: Page::Create,
            ..Default::default()
        };
        assert!(screen.confirmation(Command::Go(Page::Create)).is_some());
        assert!(screen.confirmation(Command::Go(Page::Join)).is_some());
        screen.build(None)?;
        assert_eq!(screen.text(Field::Endpoint), "");
        assert!(screen.work(Command::Create).is_err());
        Ok(())
    }

    #[test]
    fn numeric_fields_reject_truncation_and_zoom_uses_the_acknowledged_value() -> io::Result<()> {
        let mut screen = Screen::default();
        screen.input(Field::Zoom, "", " 150 ");
        screen.input(Field::MaxBytes, "", u64::MAX.to_string());
        screen.input(Field::MaxItems, "", "4294967296");
        assert_eq!(screen.number(Field::MaxBytes)?, u64::MAX);
        assert!(screen.policy_limit(Field::MaxItems).is_err());
        let job = screen.work(Command::Zoom)?;
        let Element::Input(_, _, value) = &mut screen.elements[0] else {
            panic!("zoom field")
        };
        *value = "65686".into(); // Would truncate to 150 as u16.
        assert!(screen.work(Command::Zoom).is_err());
        let update = job.execute(&mut |r| {
            assert_eq!(r, R::SetZoom(150));
            ControlReply::new(Reply::Ok)
        })?;
        assert!(matches!(update, Update::Zoom(150)));
        Ok(())
    }

    #[test]
    fn pause_refresh_does_not_replace_the_settings_form() -> io::Result<()> {
        let screen = Screen {
            page: Page::Settings,
            ..Default::default()
        };
        let update = screen.work(Command::Pause)?.execute(&mut |r| {
            ControlReply::new(match r {
                R::Pause(i64::MAX) => Reply::Ok,
                R::Runtime => Reply::Runtime(RuntimeStatus {
                    paused: true,
                    ..Default::default()
                }),
                _ => panic!("unexpected form reload"),
            })
        })?;
        assert!(
            matches!(update, Update::Reply(ControlReply { response: Reply::Runtime(runtime), .. }) if runtime.paused)
        );
        Ok(())
    }

    #[test]
    fn preferences_preserve_concurrent_pause_and_service_changes() -> io::Result<()> {
        let screen = Screen {
            config: Config {
                file_sync_enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let latest = Config {
            pause_until_ms: Some(i64::MAX),
            builtin_server: true,
            ..Default::default()
        };
        let mut sent = false;
        let work = Work {
            request: Some(R::SetConfig(screen.config)),
            target: Some(Page::Settings),
        };
        work.execute(&mut |req| {
            ControlReply::new(match req {
                R::GetConfig => Reply::Config(latest.clone()),
                R::SetConfig(saved) => {
                    assert_eq!(
                        saved,
                        Config {
                            file_sync_enabled: true,
                            ..latest.clone()
                        }
                    );
                    sent = true;
                    Reply::Ok
                }
                R::Runtime => Reply::Runtime(RuntimeStatus::default()),
                _ => panic!("wrong request"),
            })
        })?;
        assert!(sent);
        Ok(())
    }
}
