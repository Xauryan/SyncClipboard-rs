# SyncClipboard-rs v1.2.0 全平台 UI/UX 打磨规范

> **定位**：面向 Wave 2C（Android 全站 MIUIX 重构 + QuickSheet + Multi-Profile）与 Wave 2D（Windows / macOS / Linux + `sc-ui-core` 桌面质感升级）的**可直接照图实现**规格书。所有组件名、API 签名、依赖坐标、体积预算与文件落点均已逐一对照源码与 Maven Central `Compose-Miuix 0.9.3` 实测核验。

---

## 1. 共同的“30 秒开箱即用”体验原则与文案去极客化改造

### 1.1 现状痛点盘点（基于四端真实源码审计）

| 痛点维度 | 具体代码定位与问题 |
| --- | --- |
| **极客黑话直出首屏** | Android [Pairing.kt:85](/home/wztxy/Code/SyncClipboard-rs/platform/android/ui-main/src/main/java/dev/syncclip/Pairing.kt:85)（`粘贴 syncclip://pair 邀请`、`SPKI 指纹`、`正在查找匿名服务…`、`管理员签名公钥（64 位十六进制）`）、[VaultSettings.kt:33](/home/wztxy/Code/SyncClipboard-rs/platform/android/ui-main/src/main/java/dev/syncclip/VaultSettings.kt:33)（`第 $epoch 代内容密钥`、`Bech32m 恢复码`）；桌面 [desktop.rs:241](/home/wztxy/Code/SyncClipboard-rs/crates/sc-ui-core/src/desktop.rs:241) 与 [Manager.swift:165](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/Manager.swift:165)（`TLS 访问`、`host:port`、`mDNS 广播`、`单个文件上限（字节）`直接让用户填 `16777216`、`激活历史项`）。 |
| **渐进披露缺失，表单过载** | 桌面 `Create` / `Join`（[desktop.rs:244-275](/home/wztxy/Code/SyncClipboard-rs/crates/sc-ui-core/src/desktop.rs:244-275)、[Manager.swift:165-186](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/Manager.swift:165-186)）即使用户未勾选加密空间或使用新版 `v=2` 邀请码，仍把**加密口令、系统密钥库、旧版加密勾选框、64 位十六进制管理员公钥**全铺在主界面上；Android [Settings.kt:23](/home/wztxy/Code/SyncClipboard-rs/platform/android/ui-main/src/main/java/dev/syncclip/Settings.kt:23) 与 [BackgroundSync.kt:15](/home/wztxy/Code/SyncClipboard-rs/platform/android/ui-main/src/main/java/dev/syncclip/BackgroundSync.kt:15) 将按钮、滑块、权限说明平铺成一长列，毫无分组层次。 |
| **状态与反馈渠道错位** | Windows [win.rs:172](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-win/src/win.rs:172) / macOS [History.swift:320](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/History.swift:320) 把**错误提示塞进窗口标题栏**，长文案直接被截断且用户几乎不看标题栏；Android [MainActivity.kt:173](/home/wztxy/Code/SyncClipboard-rs/platform/android/ui-main/src/main/java/dev/syncclip/MainActivity.kt:173) 把所有轻提示和错误全部弹成**阻断式 `AlertDialog`**；四端历史页均无空状态引导，桌面批量操作栏在**选中 0 条时仍常驻占位**。 |
| **视觉未融入系统原生质感** | Android 未调用 `enableEdgeToEdge()`，Manifest 写死亮色主题（深色模式冷启动白屏闪烁），`SecretField` 用原生无样式 `EditText` 突兀混排；Windows [render.rs:41](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-win/src/win/render.rs:41) 调用 `GetSysColor(COLOR_WINDOW)` 在 Win10/11 深色模式下**恒定返回纯白**，且无暗色标题栏/圆角卡片；macOS 无 `NSVisualEffectView` 毛玻璃、几乎全为纯文字按钮（缺 SF Symbols）；Linux [panel.rs:356](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-linux/src/panel.rs:356) 整套 UI 只有 1 行 `font-size` CSS。 |
| **国际化缺失** | 四端目前几乎全部硬编码中文；Android `:ui-main` 甚至尚无 `res/values/strings.xml`。v1.2.0 Android 必须交付完整的 `values/strings.xml`（英文默认）+ `values-zh-rCN/strings.xml`（简体中文），桌面端同步遵循统一去极客化人话文案。 |

---

### 1.2 共同的“30 秒开箱即用”五大体验铁律

1. **首屏只给 1 条主路径 + 1 句人话说明**：未配对时，移动端突出「扫码加入设备」，桌面端突出两张清晰分工的卡片（「在这台电脑建立同步」vs「加入已有设备」），15 秒内完成首次配对。
2. **默认零术语，技术细节进「安全核对 / 诊断」二层**：`SPKI`、`epoch`、`Bech32m`、`CAS`、`mDNS`、`host:port`、`syncclip://pair` 一律不出现在主标题与主要按钮上；仅在需要核对指纹/查看诊断时以人类可读的分段编码呈现。
3. **渐进式显露（Progressive Disclosure）**：
   - 未勾选「端到端加密」时，彻底隐藏口令/密钥库表单；
   - 新版 `v=2` 邀请码自动识别模式与管理员身份，隐藏旧版兼容输入框（折叠进「旧版邀请选项」）；
   - 多选工具栏在勾选 `≥ 1` 项时才浮现；
   - Android 安装后**绝不弹窗索取任何权限**，仅在用户开启对应功能开关（扫码/通知/截屏/验证码）的瞬间按需引导。
4. **状态常驻可视，轻提示不阻断**：
   - 四端均提供固定位置的状态指示点（绿 = 已连接、琥珀 = 已暂停/省电/重连中、灰 = 离线/未配对、红 = 需处理错误）；
   - 普通操作结果（已复制 / 已保存 / 已清理）用非阻断式 Snackbar / 底部状态栏闪现 3 秒，仅不可逆操作（永久删除、吊销设备、轮换密钥、公网开放）弹二次确认。
5. **人话单位与容错输入**：所有文件/缓存大小一律显示/输入 `MB` / `GB`（如 `16 MB`、`256 MB`），绝不让用户算字节；所有地址与邀请码输入自动 `trim()` 並去除误粘的换行与空格。

---

### 1.3 统一去极客化人话文案规范（中英双语）

| 场景 | 旧版极客文案（废止） | v1.2.0 简体中文（主标题 / 副说明） | v1.2.0 English (Title / Subtitle) |
| --- | --- | --- | --- |
| **本机建服务** | `在本机创建同步服务` / `运行内置同步服务` | **在这台电脑建立同步** / 第一台设备选这里，无需额外服务器，手机可直接扫码连入 | **Start Sync on This PC** / Best for your first device — no extra server needed |
| **加入已有服务** | `加入已有服务` / `粘贴 syncclip://pair 邀请` | **加入已有设备** / 扫描或粘贴另一台设备生成的配对邀请 | **Join Existing Space** / Scan a QR code or paste an invite from another device |
| **局域网访问** | `允许可信局域网设备通过 TLS 访问` | **允许同一 Wi-Fi 下的设备连接** / 仅在家庭或办公等可信 Wi-Fi 中开启，全程加密传输 | **Allow Devices on Same Wi-Fi** / Turn on only on trusted home or office networks (encrypted) |
| **局域网发现** | `正在查找匿名服务…` / `通过 mDNS 广播` | **发现附近的电脑** / 正在搜索同一 Wi-Fi 下的设备…（仅定位地址，仍需邀请码验证身份） | **Find Nearby Computers** / Searching on this Wi-Fi… (address only; invite still verifies identity) |
| **服务器地址** | `服务地址 host:port（可留空自动选择）` | **服务器地址** / 如 `192.168.1.10:8765`，留空将自动获取 | **Server Address** / e.g. `192.168.1.10:8765` (leave blank to auto-detect) |
| **服务器指纹** | `服务器 SPKI 指纹` | **安全校验码** / 与电脑端核对一致后即可放心连接 | **Security Fingerprint** / Verify this matches your host device before connecting |
| **标准 vs 加密** | `标准空间` / `创建端到端加密空间` | **标准同步**（推荐，支持文件、文件夹与快捷指令） / **端到端加密空间**（仅你的设备可解密，服务器不可见内容） | **Standard Sync** (Recommended · files, folders & Shortcuts) / **End-to-End Encrypted** (Zero-knowledge · only your devices can read) |
| **密钥代次** | `唯一管理员 · 第 $epoch 代内容密钥` | **管理员 · 加密密钥版本 #$epoch**（`epoch=0` 时显示「等待完成密钥初始化」） | **Admin · Encryption Key #$epoch** (when 0: "Waiting for key setup") |
| **恢复码** | `Bech32m 恢复码仅能恢复内容密钥，不能恢复管理员签名身份` | **安全恢复码** / 请离线妥善保管。遗忘口令时可用它找回历史内容（无法替代管理员审批新设备） | **Recovery Code** / Keep offline in a safe place. Restores synced content if locked out (cannot replace admin approval) |
| **硬件解锁** | `使用本机硬件密钥解锁` / `OS 钥匙串` | **本机免密解锁** / 使用系统安全芯片自动解锁，无需每次输入口令 | **Auto-Unlock on This Device** / Uses secure device keystore so you won't need to retype your passphrase |
| **后台权限状态** | `正在监听 · Root` / `仅手动入口` | **自动后台同步（Root）** / **自动后台同步（Shizuku）** / **仅手动同步**（可用快捷磁贴、浮窗与分享菜单） | **Auto Background Sync (Root)** / **Auto Background Sync (Shizuku)** / **Manual Sync Only** (use Quick Sheet, tiles & Share) |
| **激活历史项** | `激活` / `激活历史项后自动粘贴` | **复制** / **点击历史记录后自动粘贴** | **Copy** / **Auto-Paste When Selecting History** |
| **本地缓存** | `CAS 配额` / `CAS 已用空间` | **本地缓存空间** / 已用 `48 MB / 256 MB` · 清理缓存不会删除历史记录，需要时可重新下载 | **Local Cache** / `48 MB / 256 MB` used · Clearing frees space without losing history |
| **常见错误翻译** | `配对失败，请检查服务地址、指纹、邀请有效期和空间类型` | **连接未成功** · 邀请码可能已过期（5 分钟有效）或手机与电脑不在同一网络，请重新扫码重试 | **Couldn't Connect** · The invite may have expired (valid 5 min) or devices aren't on the same network |

---

## 2. Android 全站 MIUIX 重构详细设计（对应 Wave 2C）

### 2.1 依赖清单、构建兼容性与主题体系

#### 1) `:ui-main/build.gradle.kts` 精确依赖与裁剪边界

- **彻底移除 Material 3**（严格遵守 ADR-06 / ADR-11 零双套 UI 原则），**不引入 `miuix-blur`**（避免 AGSL `RuntimeShader` / `RenderEffect` 离屏合成开销、中低端机滑动掉帧及 Android 9–11 降级割裂），**不引入 `material-icons-extended`**（`miuix-icons-android:0.9.3` 内置 156 枚 HyperOS 风格矢量图标，已完全覆盖本项目所需）。
- **AGP 9.1.1 / Kotlin 2.3.20 / `compileSdk 36` 兼容性实测结论**：
  - `miuix-ui-android:0.9.3` POM 依赖 `org.jetbrains.compose.foundation:foundation:1.11.1`、`androidx.navigationevent:navigationevent-compose-android:1.1.2` 与 `kotlin-stdlib:2.4.0`；
  - Kotlin `2.3.20` 具备 `+1` 前向元数据兼容能力（可读取 Kotlin `2.4.0` 元数据；若构建中出现 stdlib 对齐警告可将 root 插件微升至 `2.3.21`）；
  - **必须将 `:ui-main` 的 `compose-bom` 从 `2025.10.01` 升级至 `2026.05.00`、`activity-compose` 从 `1.11.0` 升级至 `1.13.0`**，避免 `LocalOverscrollFactory` / `NavigationEvent` 与旧 Compose 运行时版本冲突；
  - 保留 `android.enableR8.fullMode=true`（[gradle.properties:2](/home/wztxy/Code/SyncClipboard-rs/platform/android/gradle.properties:2)）：`miuix-ui-android` 传递的 `material3-window-size-class` 未被调用，R8 Full Mode 会自动完全裁剪；移除 `androidx.compose.material3:material3` 可净省 ~700 KiB DEX，使签名 `arm64-v8a` APK 稳守 **`≤ 11.5 MiB`**（预期 `10.2–10.8 MiB`）。

```kotlin
// platform/android/ui-main/build.gradle.kts
dependencies {
    testImplementation("junit:junit:4.13.2")
    implementation(project(":rust-bridge"))
    implementation(project(":system-integration"))
    implementation("com.google.zxing:core:3.5.3")

    // Compose Runtime/Foundation/UI (升级以匹配 miuix 0.9.3)
    implementation(platform("androidx.compose:compose-bom:2026.05.00"))
    implementation("androidx.activity:activity-compose:1.13.0")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.ui:ui")

    // Compose-Miuix 0.9.3 (严禁引入 miuix-blur / material3 / material-icons-extended)
    implementation("top.yukonga.miuix.kmp:miuix-ui-android:0.9.3")
    implementation("top.yukonga.miuix.kmp:miuix-preference-android:0.9.3")
    implementation("top.yukonga.miuix.kmp:miuix-icons-android:0.9.3")
}
```

- **隔离守卫加固**：同步在 [quick-entry/build.gradle.kts:15](/home/wztxy/Code/SyncClipboard-rs/platform/android/quick-entry/build.gradle.kts:15)、[push-fcm/build.gradle.kts:16](/home/wztxy/Code/SyncClipboard-rs/platform/android/push-fcm/build.gradle.kts:16) 与 [.github/scripts/check-android.sh:5](/home/wztxy/Code/SyncClipboard-rs/.github/scripts/check-android.sh:5) 中把 `top.yukonga.miuix` 加入禁令清单，保证 `:quick-entry` / `:push-fcm` 零 Compose、零 MIUIX。

#### 2) 关键 API 命名核验（避开 0.7/0.8 旧版命名坑）

在 **Compose-Miuix `0.9.3`** 中，旧版 `Super*` 组件已统一重构到 `top.yukonga.miuix.kmp.preference.*` 与 `overlay.*`，开发必须使用真实 0.9.3 API：

| 常见概念 | MIUIX 0.9.3 真实组件与包名 |
| --- | --- |
| 开关设置项 (`SuperSwitch`) | `top.yukonga.miuix.kmp.preference.SwitchPreference` |
| 箭头跳转项 (`SuperArrow`) | `top.yukonga.miuix.kmp.preference.ArrowPreference` |
| 下拉选择项 (`SuperDropdown`) | `top.yukonga.miuix.kmp.preference.OverlayDropdownPreference` |
| 滑块设置项 (`SuperSlider`) | `top.yukonga.miuix.kmp.preference.SliderPreference` |
| 弹窗 (`SuperDialog`) | `top.yukonga.miuix.kmp.overlay.OverlayDialog` |
| 底部半屏弹窗 (`SuperBottomSheet`) | `top.yukonga.miuix.kmp.overlay.OverlayBottomSheet` |
| 分组标题 / 卡片 | `top.yukonga.miuix.kmp.basic.SmallTitle` / `Card`（内置 `miuix-squircle` 连续圆角） |
| 顶栏 / 底栏 / 脚手架 | `TopAppBar`（大标题折叠） / `SmallTopAppBar`（二级页） / `NavigationBar` + `NavigationBarItem` / `Scaffold` / `FloatingToolbar` / `SnackbarHost` |
| 按钮 / 输入框 / 进度 | `Button` / `TextButton` / `IconButton` / `TextField` / `LinearProgressIndicator` / `CircularProgressIndicator` / `Checkbox` |

#### 3) 图标全量映射（全部使用 `miuix-icons-android:0.9.3`，零外部图标库）

已核验 `top.yukonga.miuix.kmp.icon.extended.*` 全部存在：
- 底栏 3 Tab：`MiuixIcons.Notes`（剪贴板）、`MiuixIcons.Phone` 或 `MiuixIcons.CloudFill`（空间）、`MiuixIcons.Settings`（设置）
- 历史/媒体：`MiuixIcons.Search`、`MiuixIcons.Clear`、`MiuixIcons.GridView`、`MiuixIcons.ListView`、`MiuixIcons.Image`、`MiuixIcons.File`、`MiuixIcons.Folder`、`MiuixIcons.Link`、`MiuixIcons.Favorites` / `MiuixIcons.FavoritesFill`、`MiuixIcons.Pin` / `MiuixIcons.Unpin`、`MiuixIcons.Delete`、`MiuixIcons.Copy`、`MiuixIcons.Share`、`MiuixIcons.Download`、`MiuixIcons.UploadCloud`、`MiuixIcons.Paste`
- 引导/控制/安全：`MiuixIcons.Scan`、`MiuixIcons.SearchDevice`、`MiuixIcons.Pause`、`MiuixIcons.Play`、`MiuixIcons.Refresh`、`MiuixIcons.Lock`、`MiuixIcons.Unlock`、`MiuixIcons.Add`、`MiuixIcons.Edit`、`MiuixIcons.Back`、`MiuixIcons.Close`、`MiuixIcons.Ok`、`MiuixIcons.Info`、`MiuixIcons.Tune`、`MiuixIcons.Backup`、`MiuixIcons.ScreenCapture`、`MiuixIcons.Messages`

#### 4) 沉浸式边缘到边缘 + 主题与配色持久化（`AppTheme.kt`）

- **冷启动防白屏闪烁**：在 `:app` 新增 `res/values/themes.xml` 与 `res/values-night/themes.xml`（继承系统原生 `@android:style/Theme.Material.Light.NoActionBar` / `@android:style/Theme.Material.NoActionBar`，严禁引 AppCompat）：
  - `values/themes.xml`: `windowBackground = #F7F7F7`
  - `values-night/themes.xml`: `windowBackground = #000000`
  - `Theme.SyncClip.QuickSheet`: `windowIsTranslucent = true`、`windowBackground = @android:color/transparent`、`backgroundDimEnabled = false`、`windowNoTitle = true`、`windowAnimationStyle = @null`（由 Compose 控制丝滑进入/退出动画与遮罩渐变）。
- **`MainActivity.onCreate()`**：在 `super.onCreate()` 前设置强制深色窗口底色，调用 `enableEdgeToEdge()`；在 `AppTheme` 的 `SideEffect` 中用 `WindowInsetsControllerCompat(window, view)` 同步 `isAppearanceLightStatusBars = !isDark` 与 `isAppearanceLightNavigationBars = !isDark`（注：`activity-compose` 已传递 `androidx.core:core`，无需新增依赖）。
- **`ThemeStore`（`SharedPreferences("appearance")` 持久化）**：
  - `themeMode`: `SYSTEM`（默认）/ `LIGHT` / `DARK` / `OLED`（纯黑深色）
  - `dynamicColor`: `Boolean`（Android 12+ 默认 `true` 开启壁纸 Monet 取色，Android 9–11 隐藏该开关）
  - `accentSeed`: `Int`（默认 `0` = 跟随壁纸/MIUIX 蓝；提供 5 枚精选低饱和强调色点选：`海青 #006B5B`、`星蓝 #3482FF`、`靛紫 #5B6CF9`、`琥珀 #D97706`、`石墨 #525B6A`）
- **MIUIX 0.9.3 `ThemeController` + 纯黑 OLED 落地方式**：
  - 通过 `ThemeController(colorSchemeMode = ..., keyColor = ..., paletteStyle = ThemePaletteStyle.TonalSpot, colorSpec = ThemeColorSpec.Spec2021, isDark = dark)` 计算色板；
  - 当 `themeMode == OLED` 时，从 `controller.currentColors()` 派生纯黑方案并走 `MiuixTheme(colors = oledColors)`：
    ```kotlin
    val base = controller.currentColors()
    val colors = if (mode == ThemeMode.OLED) base.copy(
        surface = Color.Black,
        background = Color.Black,
        surfaceContainer = Color(0xFF141416),
        surfaceContainerHigh = Color(0xFF1E1E22),
        surfaceContainerHighest = Color(0xFF28282E),
        dividerLine = Color(0xFF222226),
    ) else base
    ```
  - 这样既保留了 HyperOS 卡片层次（`#000000` 画布上的 `#141416` 连续圆角卡片），又兼容 Android 12+ Monet 强调色。

---

### 2.2 主框架与 3-Tab 极简导航

- **脚手架结构**：根级使用 MIUIX `Scaffold(topBar = ..., bottomBar = ..., floatingToolbar = ..., snackbarHost = ...)`, 保证所有 `OverlayDialog` / `OverlayBottomSheet` / `OverlayDropdownPreference` 均自动挂载在根 `MiuixPopupHost`。
- **顶栏行为**：
  - 3 个一级 Tab 均使用 **`TopAppBar`** + `MiuixScrollBehavior()`（`Modifier.nestedScroll(scrollBehavior.nestedScrollConnection)`）：大标题随滚动平滑收起为紧凑顶栏，还原 HyperOS 标志性呼吸感；
  - 所有二级子页（`Devices`、`Vault`、`Profiles`、`Policy`、`Appearance`、`Diagnostics`）隐藏底部 `NavigationBar`，改用 **`SmallTopAppBar`** + 左上角 `MiuixIcons.Back` 返回键，系统返回手势（`BackHandler`）逐级退回。
- **极简 3-Tab 底部导航栏（`NavigationBar` + `NavigationBarItem`）**：

| Tab | 中文 / EN | 图标 | 核心职责（克制边界） |
| --- | --- | --- | --- |
| **1. 剪贴板** | 剪贴板 / Clipboard | `MiuixIcons.Notes` | 顶部紧凑可展开**同步状态 Hero 卡** + 搜索栏 + 筛选胶囊 + 历史列表/图片网格 + 媒体进度 + 多选浮栏 |
| **2. 空间** | 空间 / Space | `MiuixIcons.Phone`（有待审批时叠加红点 `Badge`） | **多服务器档案切换与管理**（新增/切换/重命名/修改地址/删除）+ **设备列表与一键扫码邀请** + 待审批卡片 + 加密空间快捷解锁/锁定 |
| **3. 设置** | 设置 / Settings | `MiuixIcons.Settings` | 6 大清晰分组设置卡片（后台同步与权限、截屏自动上传、验证码提取、省电与流量、加密空间管理、缓存/外观/诊断） |

> **为什么是「剪贴板 / 空间 / 设置」3 Tab？** 剪贴板页专注高频看/搜/复制；「空间」页天然承载多档案切换、扫码加设备、成员审批和锁库（都是“连接关系与信任边界”）；「设置」页专注本机策略与偏好。绝不把“配对/加设备/多档案”深埋在设置三级菜单里。

---

### 2.3 首次开箱引导页（Onboarding）

当活跃档案未配对（或从「空间 -> 新增档案」进入）时，隐藏底栏，展示零术语卡片流：

1. **顶部品牌区**：简洁图标 + 主标题「30 秒连接你的设备」/ `Connect in 30 Seconds` + 副说明「在电脑端打开「添加设备」，用手机扫一下即可开始同步」。
2. **主行动大卡（Primary Accent Surface）**：
   - **「扫码加入设备」**（图标 `MiuixIcons.Scan`，点击时才请求 `CAMERA` 权限；拒绝后给出「去系统设置授权」或「改为粘贴邀请码」轻提示，绝不死胡同）；
   - 扫码界面使用全屏暗色取景器 + 居中圆角扫描框 + 底部说明「离线扫码 · 仅在本机识别」+ 取消按钮（复用零 GMS `Scanner.kt`）。
3. **局域网发现卡片（自动/一键发现）**：
   - 标题「发现附近电脑」+ 副说明「同一 Wi-Fi 下的设备会出现在这里，选择后仍需邀请码核对身份」；
   - 展开后直接展示发现到的设备卡片列表（展示地址胶囊，点击自动填入覆盖地址并提示「已选中地址，请扫码或粘贴邀请码完成验证」），无结果时温和提示「暂未发现设备 · 请确认电脑端已开启局域网访问」。
4. **次要入口卡片「手动粘贴邀请码」**：
   - 单行 MIUIX `TextField`（密码遮罩 + 右侧「粘贴」快捷小按钮，自动读取剪贴板并 `trim()` 清除首尾空白换行）+ 次要按钮「下一步」。
5. **配对确认页（`ConfirmInvitation` 重设计）**：
   - **信息概览卡**：大号服务器地址、空间模式徽章（绿色「标准同步」或蓝紫色「端到端加密」）、可读 4 组安全校验码（`XXXX XXXX · XXXX XXXX ...`）+ 过期倒计时（已过期直接标红提示重新生成）；
   - **自动分流**：
     - 标准空间：一行透明提示「标准同步模式，请仅连接你自己信任的设备或服务器」+ 主按钮「确认加入」；
     - 加密空间：若 `v=2` 已内嵌管理员指纹，展示简洁核对卡（不再显示 64 位空白输入框）；旧版无 `mode`/`admin` 字段时才自动展开「旧版邀请选项」；
     - `DeviceKey.available()` 为 `true` 时默认开启 `SwitchPreference("本机免密解锁")`；仅当是唯一管理员创建或未开免密时要求必填口令，否则标注「备用口令（可选）」；
     - **`SecretField` 视觉统一改造**：外层包裹 MIUIX `squircleSurface(cornerRadius = 14.dp, color = MiuixTheme.colorScheme.surfaceContainerHigh)` + 16dp 水平内边距 + 右侧小眼睛显隐按钮 + 焦点高亮边框，内部仍保持原生 `EditText` + `CharBuffer` 零 Kotlin `String` 擦除安全不变量，且支持 `IME_ACTION_NEXT` -> `IME_ACTION_DONE` 自动跳转！

---

### 2.4 首页 / 剪贴板历史页（Tab 1）

自上而下严格控制信息密度，确保首屏即可看到 ≥ 3 条真实历史记录：

1. **顶部紧凑可展开「同步状态 Hero 卡片」**（`Card`, `16.dp` 水平边距）：
   - **收起态（默认，高度 ~88dp）**：
     - 第一行：呼吸状态点（`10.dp` 实心圆 + 在线时 2.4s 轻柔透明呼吸动画：绿 `#249B70` 在线 / 琥珀 `#ED8734` 暂停或省电受限 / 蓝 `#3482FF` 重连或同步中 / 灰 离线 / 红 错误）+ 状态主文案（如「已连接」「省电模式已暂停」「手动暂停至 18:30」）+ 右侧 **当前档案切换胶囊**（如 `家里电脑 · 加密 ▾` / `默认空间 ▾`，点击直接弹出多档案 `OverlayBottomSheet`）；
     - 第二行：左侧 **后台能力标签胶囊**（`Root · 文字/图片/文件` / `Shizuku · 文字/图片` / `仅手动` — 点击可直达后台权限设置）+ 右侧 3 枚紧凑快捷图标按钮：**上传**（`MiuixIcons.UploadCloud`）、**拉取**（`MiuixIcons.Download`）、**暂停/恢复**（`MiuixIcons.Pause` / `MiuixIcons.Play`，点击暂停弹出轻量快捷选项：`15 分钟` / `1 小时` / `手动恢复`）。
   - **展开态（点击卡片空白处平滑 `animateContentSize` 展开）**：显示服务器地址、待同步条数、推送唤醒通道（`FCM 唤醒已就绪` / `常规长连接`）、当前环境限制原因（电量/流量/熄屏策略），以及「查看诊断详情」文字入口。
2. **待审批提醒横幅**（仅管理员且 `pending.isNotEmpty()` 且未暂停时显示）：琥珀色柔和圆角卡，展示「有 N 台新设备申请加入」+ 缩略设备指纹 + 「核对并批准」/「查看全部」按钮。
3. **搜索与筛选区**：
   - 搜索框：圆角 MIUIX `TextField`（左侧 `MiuixIcons.Search`，有文字时右侧 `MiuixIcons.Clear` 一键清空，占位符「搜索剪贴板历史」）；
   - 筛选胶囊条（横向 `LazyRow`，`8.dp` 间距）：`全部 / 文本 / 图片 / 文件 / 链接 / 收藏 / 回收站`（加密空间自动隐藏 `收藏`、`回收站`）；选中胶囊使用 `tertiaryContainer` 背景 + `primary` 粗体文字；行尾固定放置 **列表 / 图片网格切换图标按钮**（`MiuixIcons.GridView` / `MiuixIcons.ListView`，不再仅限「图片」分类下才露出突兀的文字按钮，点击网格自动切至图片网格视图）。
4. **历史卡片与媒体传输交互**（支持 `50%–200%` 缩放因子同步缩放字号与缩略图尺寸）：
   - **普通文本 / 链接卡**：`Card` 间距 `8.dp`，内边距 `14.dp`；顶部轻量元信息行（类型小图标 + 标题或域名 + 置顶 `MiuixIcons.Pin` / 收藏 `MiuixIcons.FavoritesFill` 图标 + 相对时间如 `刚刚` / `3 分钟前`）；正文最多 3 行（`maxLines = 3`, `TextOverflow.Ellipsis`）；右侧提供一键「复制」小图标按钮（点一下直接写入剪贴板并弹 Snackbar「已复制」），点击卡片整体打开详情 `OverlayBottomSheet`（可全选文本、星标、置顶、删除/恢复、分享副本）。
   - **图片卡（列表 & 网格）**：
     - 已下载本地可解码：圆角缩略图（列表 `64.dp × zoom`，网格自适应列宽 `1:1` 方形卡，带 `12.dp` 连续圆角），点击直接进入 **全屏可缩放图片预览层**（`detectTransformGestures` 捏合 `1x–4x` + 双击 `1x/2.5x` 缩放 + `FLAG_SECURE` 在加密空间强制锁定 + 内存解码上限 `12 MiB` 零落盘 + 底部浮层按钮：**复制图片 / 分享 / 保存到相册**）。
     - **未下载超限大媒体（`MetadataOnly`）**：优雅占位框显示类型图标（图片/文件）+ 文件名/类型 + 人类可读大小（如 `PNG · 14.2 MB`）+ 明确主按钮 **「下载」**（副文案提示原因如「超出自动下载上限」或「计费网络仅手动下载」）。
     - **下载中状态**（轮询 `FETCH_JOBS` 真实 `bytes_done / total_bytes`）：平滑 `LinearProgressIndicator` + 实时进度文案（`42% · 6.0 / 14.2 MB`）+ 右侧 **「取消」** 按钮；失败/取消态显示红色简短原因 + **「重试」** 按钮。
   - **跨页多选底栏**：普通空间长按任意卡片进入多选态（卡片左上角出现 MIUIX `Checkbox`），底部平滑滑入 MIUIX `FloatingToolbar`：显示 `已选 N` + 操作图标（常规视图：`收藏` / `置顶` / `删除`；回收站视图：`恢复` / `永久删除`［>100 条拦截 + `OverlayDialog` 二次确认］）+ `关闭`。
   - **空状态**：居中大号低饱和图标 + 精准文案（无历史时：「还没有剪贴板记录 · 在电脑或手机复制内容后会出现在这里」；搜索/筛选无结果时：「没有找到匹配的记录」+「清空筛选」小按钮）。

---

### 2.5 PR #32 远端剪贴板半屏浮窗（`QuickSheetActivity` in `:ui-main`）

- **进程与架构硬约束（严守 ADR-06）**：
  - 入口磁贴 `QuickSheetTileService` 驻留在 `:quick-entry`（**零 Compose / 零 MIUIX**），由 `:app` 中的 `ClipApplication` 类型安全注入 launcher，拉起 `:ui-main` 的 `QuickSheetActivity`；
  - Manifest 属性：`android:exported="false"`、`android:excludeFromRecents="true"`、`android:taskAffinity=""`、`android:launchMode="singleTop"`、`android:theme="@style/Theme.SyncClip.QuickSheet"`；
  - `QuickSheetActivity` 持有独立 `EngineLifecycle.Lease`，**仅调用只读 `quickSnapshot` / `waitRevision` / `readItemText` / `FETCH_JOBS` 进度接口，绝对禁止碰 `Running.ui` 会话**；
  - 加密空间内强制 `FLAG_SECURE`；锁屏态通过 `unlockAndRun` 触发，磁贴副标题在锁屏或加密空间下只显示安全泛化文案（如「查看远端剪贴板」），绝不泄漏正文。
- **视觉与手势设计**：
  - 全屏半透明遮罩（`Color.Black.copy(alpha = 0.42f)` 淡入，点击遮罩直接关闭回原 App）；
  - 底部吸附 MIUIX 连续大圆角面板（顶部圆角 `28.dp`，最大高度占屏 `62%`，带 `navigationBarsPadding()`，顶部居中 `36.dp × 4.dp` 拖拽把手胶囊；向下拖拽超 `72.dp` 或按返回键平滑滑出并 `finish()` + `overrideActivityTransition` 零闪烁回到原 App）；
  - **顶部标题栏（紧凑 44dp）**：左侧当前档案名 + 绿/灰连接小点 + 同步刷新图标（`MiuixIcons.Refresh`）；右侧关闭图标（`MiuixIcons.Close`）。
  - **主预览卡片区（动态适配内容类型）**：
    - **文本 / 链接**：浅底圆角容器内可滚动展示最多 8 行全文预览 + 右上角字数/类型角标；
    - **图片**：最大高度 `220.dp` 圆角预览图（点击原地切换全屏捏合缩放，E2EE 全程内存解码）；
    - **文件 / 未下载大媒体**：文件图标 + 文件名 + 大小 + 「下载」按钮；下载中展示真实百分比进度条与「取消」，失败展示「重试」。
  - **一键快捷操作行**（`Row` 等宽胶囊按钮）：
    - 主操作：**「复制」**（`Button`，主色调填充，写入剪贴板后轻震动 + 简短 Toast「已复制」并自动收起浮窗回到原 App 方便用户立刻粘贴！）；
    - 次操作：**「分享」**（走 `ExportProvider` 系统分享）、**「保存」**（仅图片/文件显示，流式写入系统相册/下载目录）、**「打开」**（仅链接/文件显示，调用 `ACTION_VIEW`）。
  - **底部最近 8–12 条横向去重切换条**（使用 Wave 1 新增的 `HistoryQuery.recent_first = true`）：
    - `LazyRow` 展示最近 8–12 条去重记录（每张微缩胶囊 `92.dp × 54.dp`：文本显示类型小标 + 2 行摘要，图片显示方形微缩图，文件显示扩展名标签）；当前选中项带 `2.dp` 主色描边，点击即刻切换上方主预览区。
  - **特殊状态卡片**：
    - **加密空间已锁定**：居中锁图标（`MiuixIcons.Lock`）+「加密空间已锁定」+「解锁后可查看并复制远端内容」+ 主按钮 **「前往解锁」**（跳转 `MainActivity` 并关闭浮窗）；
    - **未配对 / 暂无记录**：一行清晰说明 +「打开主界面」按钮。

---

### 2.6 多服务器档案（Multi-Profile）与地址编辑（PR #33 输入法优化）

- **两个无缝入口**：
  1. **高频快速切换**：点击首页 Hero 卡片右侧「档案胶囊」弹出 `OverlayBottomSheet`，列出全部档案，点一下即刻切换，底部附「管理档案 / 新增」入口；
  2. **完整管理页**（「空间」Tab 顶部区域）：展示所有 `profiles.json` 中的档案卡片。
- **档案卡片信息结构**：
  - 档案名称（如「家里 MacBook」「公司主机」，迁移自 v1.1.0 的默认为「默认空间」）+ 模式徽章（标准 / 加密）+ 当前激活绿色「使用中」角标；
  - 副行：当前服务器地址（如 `192.168.1.10:8765`）；
  - 操作区：
    - 非活跃档案：主动作「切换」+ 更多菜单（「重命名」「删除」）；
    - 活跃档案：「修改地址」（调用 `SetEndpoint`）、「重命名」（「删除」按钮置灰并说明「请先切换到其他档案再删除」）；
  - 顶部或底部醒目按钮：**「新增同步档案」**（直接进入 2.3 的扫码 / 局域网发现 / 粘贴邀请流）。
- **切换过场保护**：点击切换非活跃档案时展示不可误触的轻量进度弹窗（`正在切换至「xxx」…`），后台严格串行执行：停止 `SyncForegroundService` -> 释放活跃 Lease -> 吊销全部 `ExportProvider` 临时授权 -> 取消在途传输 -> 退役/重绑 FCM -> 启动新档案并刷新 UI。
- **修改当前服务器地址（`SetEndpoint`）弹窗（`OverlayDialog`）**：
  - 显示当前地址，提供输入框 + 快捷「搜索局域网地址」芯片列表（点击填入）+ 提示「仅更新连接地址，不改变配对身份与历史记录」；提交自动校验 `host:port` 并 `trim()`。
- **PR #33 输入法（IME）与焦点全站优化**：
  - 所有文本/地址/邀请码/口令输入框统一封装输入规范：粘贴或提交时自动 `trim()` 并剔除不可见换行；
  - 根布局统一处理 `imePadding()` 与 `Modifier.verticalScroll` 联动，弹窗（`OverlayDialog`）内输入框支持键盘弹起自动避让；
  - 多输入框表单（如修改口令：当前口令 -> 新口令 -> 确认新口令；配对确认页）配置 `KeyboardOptions(imeAction = ImeAction.Next / Done)` 与 `FocusRequester`，软键盘右下角可直接流转至下一项或提交，不遮挡操作按钮。

---

### 2.7 分组设置页详细清单（Tab 3 · HyperOS Preference 分组卡片）

采用 `SmallTitle("分组名")` + `Card { ...Preference() }` 的纯正 HyperOS 风格，每组内项与项之间无需手动插粗分割线，视觉通透克制。**安装后零主动权限弹窗，所有权限严格在用户开启对应功能时触发。**

| 分组 | 组件类型与标题 | 默认值 | 交互细节与渐进式权限引导时机 |
| --- | --- | --- | --- |
| **1. 后台同步与权限** | 状态头部卡 + `SwitchPreference`「启用后台自动同步」 | 关闭（配对后可一键开启） | 顶部小卡直观标出当前通道（`Root 监听中` / `Shizuku 监听中` / `仅手动同步`）；首次开启且 Android 13+ 时才申请 `POST_NOTIFICATIONS` 权限（拒绝仍可运行并提示原因）。 |
| | `SwitchPreference`「使用 Root 读取后台剪贴板」 | 关闭 | 持久化保存偏好（修复 v1.1.0 仅单次有效的痛点）；开启时说明以 `UID 2000 (shell)` 隔离方式读取。 |
| | `ArrowPreference`「Shizuku 授权状态」 | — | 副文案实时显示「已授权 / 未授权 / 未运行」；点击调用 `ShizukuBackend.requestPermission()`，未安装/未启动时给简洁指引。 |
| | `SwitchPreference`「后台同步图片与单文件」 | 开启（后台服务开启时生效） | 副文案「自动上传剪贴板中的图片和单个文件」。 |
| | `SwitchPreference`「加密空间允许后台写回图片」 | **关闭**（仅加密空间显示） | 显式 opt-in，开启前弹 `OverlayDialog` 透明告知：「写入系统剪贴板后，其他前台应用可读取该图片（已标记敏感）」，确认后开启（遵循 ADR-04）。 |
| **2. 截屏自动上传** | `SwitchPreference`「截屏后自动同步到其他设备」 | **关闭** | 副文案「仅上传不覆盖手机剪贴板，不排队发送旧截屏」。若后台同步未开启，下方显示柔和提示条「需开启后台同步服务才能监听截屏」+ 快捷开启按钮。 |
| | 权限健康提示卡（条件显示） | — | 开启开关时才申请相册读取权限；**专门检测 Android 14+「仅允许访问部分照片」（`READ_MEDIA_VISUAL_USER_SELECTED`）陷阱**：命中时展示琥珀警告卡「系统仅授权了部分照片，新截屏无法被检测到」+「前往授权全部照片」按钮（Root 用户同时提示「已通过 Root 通道自动兜底」）。 |
| **3. 验证码自动提取** | `SwitchPreference`「自动同步短信与通知验证码」 | **关闭** | 副文案「识别中英文验证码并静默同步到电脑，日志零明文」。开启时检测通知使用权，未授权则跳转系统设置页。 |
| | `ArrowPreference`「一键授予通知监听权限（Root）」 | — | 仅检测到 Root 可用且未获通知权限时显示；点击执行 `cmd notification allow_listener` + `ACCESS_RESTRICTED_SETTINGS` 并刷新状态。 |
| | `SwitchPreference`「短信广播兜底读取」 | **关闭** | 仅在总开关开启后显示；打开时才请求 `RECEIVE_SMS` 权限并动态启用 `SmsOtpReceiver`（默认 `enabled=false`）。 |
| | `SwitchPreference`「同时复制到本机剪贴板」 | **关闭** | 副文案「自动标记为敏感内容，防止输入法记录」。 |
| | `SwitchPreference`「60 秒后自动清理验证码」 | **开启**（普通空间可见） | 副文案「在标准同步空间中 60 秒后自动移除明文验证码」。 |
| **4. 省电与流量策略** | `SwitchPreference`「省电模式时暂停同步」 | **开启** | 系统省电模式自动挂起连接与 FCM 冷启动，退出后自动恢复。 |
| | `SwitchPreference`「移动数据（计费网络）暂停同步」 | **关闭**（或明确可切；配合下方下载上限默认 0 更顺手——注：需与 Wave 1 `MobilePolicy` 默认值完全一致） | 副文案「连接 Wi-Fi 后自动恢复；开启后移动网络下不主动同步」。 |
| | `OverlayDropdownPreference`「熄屏后断开长连接」 | **30 秒** | 选项：`立即断开` / `15 秒` / `30 秒（推荐）` / `60 秒` / `保持连接`。副文案「省电关键项，熄屏后由推送按需唤醒」。 |
| | `OverlayDropdownPreference`「Wi-Fi 自动下载媒体上限」 | **5 MB** | 选项：`仅手动下载` / `2 MB` / `5 MB（推荐）` / `20 MB` / `不限制`。超出上限的媒体在历史列表中显示「下载」按钮。 |
| | `OverlayDropdownPreference`「移动网络自动下载上限」 | **仅手动下载 (0)** | 选项：`仅手动下载（推荐）` / `1 MB` / `5 MB`。 |
| | `SwitchPreference`「收到图片自动保存到相册」 | **关闭** | 仅标准空间可用；加密空间中置灰并说明「为保护端到端加密隐私，加密空间不支持自动保存到公共相册」。 |
| **5. 加密空间管理** | `ArrowPreference`「加密空间与安全」 | — | 仅加密档案显示（副文案：「已解锁 · 密钥版本 #N」+ 待审批数量提示）；进入二级页后改为分组卡片：本机解锁（免密开关 / 修改口令）、安全恢复码（`OverlayDialog` + `Canvas` 内存绘制 + `FLAG_SECURE`，零 String）、密钥轮换（管理员）、锁定空间。 |
| | `ArrowPreference`「空间历史保留策略」 | — | 当 `caps.policy == true` 时显示，二级页使用 `SwitchPreference` + 清晰数字输入卡片（最多条数 / 保留天数 / 回收站天数 / 保护收藏与置顶）。 |
| **6. 缓存、外观与诊断** | `ArrowPreference`「本地缓存空间」 | `256 MB` 上限 | 副文案实时显示 `已用 XX MB / 256 MB`；右侧提供缓存上限下拉（`128 MB / 256 MB / 512 MB / 1 GB`）与「一键清理缓存」按钮（清理后 Snackbar 提示「已释放 XX MB · 历史记录不受影响」）。 |
| | `ArrowPreference`「外观与缩放」 | 跟随系统 · 100% | 二级页含：主题模式（跟随系统 / 浅色 / 深色 / 纯黑 OLED）、Android 12+ 动态取色（Monet）、5 枚强调色圆点、`SliderPreference` 历史缩放（`50%–200%`，步进 10%）、应用语言（跟随系统 / 简体中文 / English）。 |
| | `ArrowPreference`「同步状态与诊断」 | — | 进入独立二级诊断页：顶部健康摘要（当前档案、连接态、后台通道、推送状态、最近同步时间）+ **一键「剪贴板读写自检」**按钮（真实执行合成写入+读回校验，绿勾/红叉给出具体 OEM 权限修复指引，绝不静默吞错）+ **500 行脱敏日志查看器**（等宽滚动卡 + 一键「复制/分享脱敏日志」按钮，严格无任何剪贴板正文/口令/Token）。 |

---

## 3. Windows（Win32 + Direct2D）UI/UX 打磨方案（对应 Wave 2D）

> **技术边界**：严守纯 Win32 + Direct2D + DirectWrite（[apps/sc-ui-win/Cargo.toml](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-win/Cargo.toml) 零新增第三方 crate，不引 WebView2），当前发行体积 `635 KiB`，全部改造增量控制在 `< 50 KiB`，稳守 **`< 850 KiB`**。

### 3.1 真正跟随 Windows 10/11 深浅色模式 + DWM 原生窗体质感

- **修复深色模式恒白 Bug**（[render.rs:41](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-win/src/win/render.rs:41)）：
  - 通过轻量 `#[link(name = "advapi32")]` 调用 `RegGetValueW` 读取 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`（高对比度开启时仍优先遵循 `GetSysColor` 无障碍色板）；
  - 在 `WM_SETTINGCHANGE`（如 `ImmersiveColorSet`）时实时热刷新色板与子控件主题。
- **Windows 11 暗色标题栏与圆角**（零新依赖，通过 `#[link(name = "dwmapi")]` FFI 调用 `DwmSetWindowAttribute`）：
  - `DWMWA_USE_IMMERSIVE_DARK_MODE = 20`（老版 Win10 1903 兼容回退 `19`）：深色模式下标题栏瞬间变深色，告别“黑界面配白标题栏”的割裂感；
  - `DWMWA_WINDOW_CORNER_PREFERENCE = 33` -> `DWMWCP_ROUND (2)`：Win11 原生圆角窗口；
  - 去掉 `CreateWindowExW` 的 `WS_EX_TOOLWINDOW`（[win.rs:647](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-win/src/win.rs:647)）或改为常规可驻留顶层窗口（按初始 DPI 缩放默认尺寸 `680×760`），让窗口标题栏高度、关闭按钮和圆角彻底符合 Win11 现代观感。
- **原生子控件深色融合**：
  - 通过 `#[link(name = "uxtheme")]` 对每个新建 `BUTTON` / `EDIT` / 窗口滚动条调用 `SetWindowTheme(hwnd, w!("DarkMode_Explorer"), None)`（亮色模式传 `w!("Explorer")`）；
  - 在 `procedure` 处理 `WM_CTLCOLORSTATIC`、`WM_CTLCOLOREDIT`、`WM_CTLCOLORBTN`，返回缓存的深/亮色 `HBRUSH` 并调用 `SetTextColor` / `SetBkColor`，消灭深色模式下控件四周的白块！
- **Win11 精致色板（非高对比度）**：
  - **亮色**：画布 `#F3F3F3`、卡片 `#FFFFFF`、边框 `#E5E5E5`、悬浮 `#F9F9F9`、选中 `#EBF3FF` + 左侧 `3px` 强调竖条 `#0067C0`、主文字 `#1A1A1A`、次文字 `#616161`；
  - **深色**：画布 `#1C1C1C`、卡片 `#272727`、边框 `#353535`、悬浮 `#2E2E2E`、选中 `#1E324A` + 左侧 `3px` 强调竖条 `#60CDFF`、主文字 `#F2F2F2`、次文字 `#A6A6A6`。

### 3.2 Direct2D 历史卡片、字体层级与空状态升级（[render.rs](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-win/src/win/render.rs)）

- **三层 DirectWrite 排版**（优先 `"Segoe UI Variable Text"`，系统无则自动回退 `"Segoe UI"`）：
  - `title_format`：`14.5 * scale` + `DWRITE_FONT_WEIGHT_SEMI_BOLD`（标题/首行摘要）；
  - `body_format`：`13.5 * scale` + `DWRITE_FONT_WEIGHT_NORMAL`（次级正文，2 行裁切）；
  - `meta_format`：`11.5 * scale` + `DWRITE_FONT_WEIGHT_NORMAL`（类型标签 / 文件大小 / 相对时间 / 快捷键提示）。
- **圆角卡片绘制**：
  - 每条记录用 `FillRoundedRectangle(r = 8.0 * s)` 绘制独立浮起卡片（左右留 `10*s` 边距，卡片间留 `6*s` 间隙）+ `1px` 柔和边框；
  - 选中态除柔和淡蓝底色外，在卡片最左侧绘制 `3*s` 宽的圆角强调条；监听 `WM_MOUSEMOVE` + `TrackMouseEvent(TME_LEAVE)` 增加轻柔的 **Hover 高亮态**；
  - 勾选框改用 `DrawRoundedRectangle(r = 3*s)` + 内部对勾路径（`DrawLine` 两笔）代替生硬实心方块；
  - 缩略图增加圆角裁剪框（或 1px 细边框），图片在列表态右侧/左侧保持比例居中；
  - 每张卡片右上角绘制微型徽章（置顶/星标符号 + 类型标签如 `图片` / `文件 · 4.2 MB` / `链接`）。
- **空状态绘制**：当 `rows.items.is_empty()` 时，在 Direct2D 视口居中绘制柔和引导文案（主标题「暂无剪贴板记录」或「未找到匹配结果」+ 副文案「复制任意文字或图片后将自动同步到这里 · 按 Enter 粘贴 · Esc 关闭」），告别空白页面。
- **二维码卡片化**（[render.rs:300-340](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-win/src/win/render.rs:300-340)）：在白色二维码外绘制 `12*s` 圆角白底卡片 + 柔和 `1px` 边框与居中投影框，视觉立刻从“像素块”变成“扫码卡片”。

### 3.3 布局、状态底栏与共用表单升级（[controls.rs](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-win/src/win/controls.rs) + [desktop.rs](/home/wztxy/Code/SyncClipboard-rs/crates/sc-ui-core/src/desktop.rs)）

- **底部专用状态与提示条（告别标题栏报错）**：
  - 在 Direct2D 底部预留 `30 * scale` 高度的状态栏（`bottom_bar`）：左侧绘制状态圆点（绿/琥珀/灰/红）+ 状态或错误/成功提示文案（如「已连接 · 待同步 0」或红色「连接超时，正在重连」）；右侧在历史页固定展示柔和快捷键提示 `↑↓ 选择  Enter 粘贴  Shift+Enter 纯文本  Esc 关闭`。窗口标题回归干净的 `"SyncClipboard"`。
- **动态批量操作栏**：当 `self.checked.is_empty()` 时**不创建/不占位**批量按钮行（释放整整一行高度给历史列表），仅在勾选 `≥ 1` 项时滑出「已选 N · 星标 · 置顶 · 删除/恢复 · 清空」。
- **筛选条排布解绑**：不再把 9 个按钮硬挤成 `width / 9`（窄屏文字截断），按内容宽度自适应排列（`全部 / 文本 / 图片 / 文件 / 链接 / 星标 / 置顶 / 回收站` + 右对齐 `网格` 切换），顶部导航栏当前激活页使用 `BS_DEFPUSHBUTTON` / 高亮标记。
- **与 Linux 共用 [crates/sc-ui-core/src/desktop.rs](/home/wztxy/Code/SyncClipboard-rs/crates/sc-ui-core/src/desktop.rs) 表单结构化升级**：
  - 为 `Element` 增加轻量语义变体：`Heading(String)`、`Section(String)`、`Hint(String)`、`PrimaryButton(String, Command)`、`DangerButton(String, Command)`、`Banner(String, Option<Command>)`；
  - **`Create` / `Join` 渐进显露**：在 `Screen` 上记录表单联动状态——未勾选「端到端加密」时**不渲染**口令与系统密钥库控件；`Join` 默认只展示「粘贴邀请码 + 搜索附近电脑 + 加入」；把「旧版加密邀请选项（管理员公钥）」收入可展开开关，勾选后才出现；
  - **人话单位**：文件大小上限输入字段改为 **`MB`**（UI 显示/解析 MiB，写回 `Config.file_sync_max_bytes` 时乘 `1024 * 1024`）；
  - **新增 CAS 本地缓存管理项**：在 `Settings` 新增「本地缓存（已用 XX MB / 上限 1024 MB）」与「清理缓存」按钮（对接 Wave 1 的缓存统计/清理 IPC）。

---

## 4. macOS（Swift + AppKit）UI/UX 打磨方案（对应 Wave 2D）

> **技术边界**：纯 Swift + AppKit（`LSMinimumSystemVersion = 13.0`），严格遵守 Xcode 16 / Swift 6 `@MainActor` 与 `Sendable` 零告警，不引入 SwiftUI 或外部 SPM 包。

### 4.1 原生毛玻璃材质与菜单栏微质感（[main.swift](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/main.swift)）

- **`NSVisualEffectView` 背景层**：
  - `HistoryPanel`（[History.swift:89](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/History.swift:89)）根视图改用 `NSVisualEffectView`：`material = .hudWindow`（或 `.popover`）、`blendingMode = .behindWindow`、`state = .active`，窗口设置 `isOpaque = false`、`backgroundColor = .clear`、`titlebarAppearsTransparent = true`、`titleVisibility = .hidden`、`styleMask.insert(.fullSizeContentView)`；
  - `Manager` 窗口（[Manager.swift:62](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/Manager.swift:62)）采用 `titlebarAppearsTransparent = true` + 浅/深自适应 `NSColor.windowBackgroundColor`，内部每个设置/引导分组使用圆角 `NSBox`（`boxType = .custom`、`cornerRadius = 10`、`fillColor = .controlBackgroundColor`、`borderColor = .separatorColor`、`borderWidth = 0.5`）。
- **动态菜单栏图标与带图标菜单**：
  - 根据 `Runtime` 状态动态切换状态栏 SF Symbol（均为 `isTemplate = true` 自动适配深浅菜单栏）：
    - 正常在线：`doc.on.clipboard`
    - 已暂停：`doc.on.clipboard` 叠加 tooltip，或 `pause.circle`
    - 待审批 / 错误：`exclamationmark.circle`（待审批时标题显示小点或菜单首行高亮提示）
    - 加密已锁定：`lock.doc`
  - 右键菜单每项补齐 SF Symbols（`clock.arrow.circlepath` 打开历史、`arrow.up.circle` 上传、`arrow.down.circle` 拉取、`pause.circle`/`play.circle` 暂停恢复、`qrcode` 添加设备、`gearshape` 设置、`lock.shield` 加密空间、`power` 退出）及快捷键标注（`⌃⌥V`）。

### 4.2 历史浮窗（[History.swift](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/History.swift)）深度升级

- **双行高信息密度卡片 Cell**：
  - 列表态 `rowHeight = 68 * scale`（替换当前 56pt 单行浪费），每个 `NSTableCellView` 内部使用圆角内容底卡（选中态系统原生 `.selectionHighlightStyle = .regular` + 柔和圆角）：
    - 左侧：仅当进入多选或悬浮勾选区时清爽对齐 `NSButton(checkbox)`；图片条目显示 `48×48 * scale` 圆角缩略图（`wantsLayer = true; layer?.cornerRadius = 6; layer?.masksToBounds = true`），非图片条目显示柔和底色的类型 SF Symbol（`doc.text` / `link` / `doc` / `folder`）；
    - 右侧两行排版：第一行（`13.5 * scale`, `.semibold`）显示标题或首行正文 + 右侧置顶 `pin.fill` / 收藏 `star.fill` 图标与大小/相对时间（`11 * scale`, `.secondaryLabelColor`）；第二行（`12.5 * scale`, `.secondaryLabelColor`, `maximumNumberOfLines = 2`）显示清晰正文预览。
  - 网格态：每格圆角图片卡片（`cornerRadius = 8`）+ 底部半透明渐变/紧凑标题条。
- **SF Symbols 替换纯文字工具栏**：
  - 筛选栏保持紧凑 `NSSegmentedControl`（`segmentStyle = .capsule`），右侧紧跟 SF Symbol 图标按钮：`square.grid.2x2` / `list.bullet`（网格切换）、`qrcode`（快速添加设备）、`gearshape`（设置）；
  - 批量操作栏（`bar`）在 `checked.isEmpty` 时设为 `bar.isHidden = true`（`NSStackView` 自动回收高度！），勾选后才平滑出现带图标的「收藏 / 置顶 / 删除或恢复 / 永久删除 / 清空」。
- **底部原生状态条（替代标题栏报错）**：
  - 底部 `28pt` `NSStackView`：左侧 `8pt` 状态圆点（绿/琥珀/灰/红）+ 状态或错误提示 `NSTextField`；右侧弱对比快捷键提示 `⏎ 粘贴 · ⇧⏎ 纯文本 · ⎋ 关闭`。
- **完整键盘极速操控修复**：
  - 新增 `@MainActor final class HistoryTableView: NSTableView` 与 `HistoryPanel.keyDown`：即使焦点不在 `NSSearchField`（例如用户点击了筛选或列表行），按下 `↑ / ↓ / ← / →`、`Return`（粘贴）、`Shift+Return`（纯文本粘贴）、`Escape`（关闭）、`⌘F`（重新聚焦搜索框）、`Space`（快速预览/勾选）均可零中断响应；
  - 空状态视图：列表为空时在 `NSScrollView` 之上叠加居中 `NSStackView`（`doc.on.clipboard` 32pt SF Symbol + 主副文案）。

### 4.3 向导、二维码与设置窗口（[Manager.swift](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/Manager.swift)）

- **顶部 Segmented 导航栏**：将 3 个平铺 `ActionButton("历史", "添加设备", "设置")` 升级为带 SF Symbols 的 `NSSegmentedControl`，当前页面一目了然。
- **Onboarding 双卡引导**：两张并列/堆叠圆角 `NSBox` 卡片——「在这台 Mac 建立同步」（`desktopcomputer` 图标 + 主按钮 `keyEquivalent = "\r"` 蓝色强调）与「加入已有设备」（`qrcode.viewfinder` 图标 + 次按钮），一眼看懂。
- **渐进显露与内联局域网发现**：
  - `Create` / `Join` 勾选「端到端加密」时动态 `isHidden = !checked` 展开/收起口令与钥匙串卡片；旧版管理员公钥折叠进「旧版邀请选项」切换；
  - 局域网发现不再弹出简陋的 `NSAlert + NSPopUpButton`（[Manager.swift:329](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/Manager.swift:329)），而是直接在 `Join` 页下方渲染可点击的地址胶囊按钮列表；
  - **二维码卡片升级**：`QRView` 外包圆角白底 `NSBox`（`cornerRadius = 14`, 阴影 `NSShadow`）+ 顶部实时倒计时标签（`还剩 4:52 有效`）+ 主按钮「复制邀请码」（点击后原位变绿勾「已安全复制 · 不进历史」2 秒）；
  - 设置页分组卡片（同步控制 / 服务与网络 / 文件与缓存［MB 单位 + CAS 占用与一键清理］/ 外观缩放［`NSSlider` 实时预览替代纯数字输入］/ 隐私与加密空间）。
- **Swift 6 `@MainActor` 合规底线**：所有新增 `NSView` / `NSBox` / `NSTableView` 子类均显式标注 `@MainActor`，异步 IPC 延续 [Control.swift:99](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/Control.swift:99) 的「仅不可变 `Data` 跨队列、回调回 `@MainActor`」模式，保证 `swift build -c release` 与 `.github/scripts/check-macos.sh` 零警告。

---

## 5. Linux（GTK4）UI/UX 打磨方案（对应 Wave 2D）

> **技术边界**：仅依赖现有 `gtk4` (`features = ["v4_8"]`, `libgtk-4-dev`)，严禁引入 `libadwaita` 或任何额外 C 库；严格保持默认 `GSK_RENDERER=cairo` 流畅渲染；当前发行体积 `786 KiB`，预计增量 `< 30 KiB`，稳守 **`< 950 KiB`**。

### 5.1 精修内联 CSS（GTK 4.8+ 全桌面自适应，Cairo 零卡顿）

> **避坑铁律**：`apps/sc-ui-linux/Cargo.toml` 锁在 `v4_8`，**严禁使用 GTK 4.10+ 才支持的 `color-mix()`**，也**严禁使用昂贵的 CSS `blur()` 滤镜**。统一使用 `@theme_bg_color`、`@theme_base_color`、`@theme_fg_color`、`@theme_selected_bg_color`、`@borders` 及 `alpha(...)`，自动完美适配 GNOME Adwaita（浅/深）、Ubuntu Yaru 与 KDE Breeze-GTK。

直接注入 [panel.rs:356](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-linux/src/panel.rs:356) 的 `CssProvider`（按 `zoom` 动态拼入字号）：

```css
window.syncclip { font-size: {14*zoom/100}px; }
.sc-nav button { border-radius: 8px; padding: 6px 12px; font-weight: 600; }
.sc-nav button.sc-active { background: alpha(@theme_selected_bg_color, 0.16); color: @theme_selected_bg_color; }
.sc-pill { border-radius: 999px; padding: 4px 12px; min-height: 26px; }
.sc-pill:checked { background: alpha(@theme_selected_bg_color, 0.18); color: @theme_selected_bg_color; border-color: alpha(@theme_selected_bg_color, 0.45); }
.sc-card { background: @theme_base_color; border: 1px solid alpha(@borders, 0.65); border-radius: 12px; padding: 12px; }
.sc-row { background: @theme_base_color; border: 1px solid alpha(@borders, 0.55); border-radius: 10px; padding: 10px 12px; margin: 3px 2px; }
.sc-row-title { font-weight: 600; }
.sc-muted { opacity: 0.68; font-size: 0.9em; }
.sc-badge { border-radius: 999px; padding: 1px 8px; font-size: 0.8em; background: alpha(@theme_fg_color, 0.08); }
.sc-thumb { border-radius: 8px; border: 1px solid alpha(@borders, 0.45); }
.sc-banner { border-radius: 10px; padding: 8px 12px; background: alpha(#e6a100, 0.16); border: 1px solid alpha(#e6a100, 0.45); }
.sc-qr-frame { background: #ffffff; border: 1px solid alpha(@borders, 0.6); border-radius: 14px; padding: 12px; }
.sc-status-bar { border-top: 1px solid alpha(@borders, 0.5); padding-top: 8px; }
.sc-dot { min-width: 8px; min-height: 8px; border-radius: 999px; }
.sc-dot-online { background: #249b70; }
.sc-dot-paused { background: #ed8734; }
.sc-dot-offline { background: alpha(@theme_fg_color, 0.35); }
.sc-dot-error { background: #e03e3e; }
.sc-empty-title { font-size: 1.15em; font-weight: 600; opacity: 0.85; }
```

### 5.2 布局、卡片工厂与键盘交互升级（[panel.rs](/home/wztxy/Code/SyncClipboard-rs/apps/sc-ui-linux/src/panel.rs)）

- **顶部导航与胶囊筛选**：
  - 顶栏使用左对齐 3 枚导航按钮（当前激活页动态加 `.sc-active` CSS 类）+ 右侧紧凑连接状态胶囊；
  - 筛选按钮全部加 `.sc-pill` 样式，回收站态切换标签平滑更新；
  - **批量操作栏改用 `gtk::Revealer`**：`revealer.set_reveal_child(!self.checked.borrow().is_empty())`，勾选 0 条时完全收起，不占垂直空间。
- **富卡片 `SignalListItemFactory` + 空状态 `gtk::Stack`**：
  - `scroller` 外套 `gtk::Stack`：`"list"` 页为 `ListView`/`GridView`，`"empty"` 页为居中空状态卡（根据 `search.text().is_empty()` 切换「暂无剪贴板记录」与「未找到匹配记录」）；
  - 列表项 `.sc-row` 拆分为三区：`CheckButton` + 可选圆角图片 `.sc-thumb` + 垂直 `Box`（顶部 `Box` 放 `.sc-row-title` + `.sc-badge` 类型/大小/时间 + 星标置顶标识；下方 2 行 `.sc-muted` 预览正文），消除原先单 `Label` 混排的粗糙感。
- **全键盘快捷键（`gtk::EventControllerKey` 绑定在 `ApplicationWindow`）**：
  - 修复当前在 `SearchEntry` 中按 `↑ / ↓` 无法移动列表选中的痛点：截获 `GDK_KEY_Up` / `GDK_KEY_Down` 直接调整 `self.selection.selected()`；
  - `Return` 激活（Wayland 下自动在底部状态条高亮胶囊提示 `已复制到剪贴板 · 按 Ctrl+V 粘贴` 3.5 秒），`Shift+Return` 纯文本粘贴；
  - `Escape` 关闭窗口、`Ctrl+F` 聚焦搜索框、`Ctrl+S` 星标、`Ctrl+P` 置顶、`Ctrl+Delete` 删除/恢复。
- **表单卡片化（消费升级后的 `sc-ui-core/desktop.rs` `Element`）**：
  - `Heading` / `Section` 自动切分多个 `.sc-card` 分组卡片（最大阅读宽度 `520px` 居中或撑满留白），`PrimaryButton` 叠加 GTK 内置 `.suggested-action`、`DangerButton` 叠加 `.destructive-action`；
  - `Element::Qr` 包裹在 `.sc-qr-frame` 白底圆角框中居中展示；
  - 底部 `.sc-status-bar` 左侧带 `.sc-dot` 语义圆点 + 状态/反馈文本，右侧弱化显示 `⏎ 粘贴 · ⎋ 关闭`。

---

## 6. Wave 2C / Wave 2D 并行实现优先级清单、避坑指南与验收检查点

### 6.1 优先级任务单（直接照单拆 Issue / PR）

| 优先级 | 归属 | 必须交付项 |
| --- | --- | --- |
| **P0（底线必做）** | **Shared (`sc-ui-core`)** | 1. 升级 [desktop.rs](/home/wztxy/Code/SyncClipboard-rs/crates/sc-ui-core/src/desktop.rs) 文案去极客化 + `Element` 语义分组变体（`Heading`/`Section`/`Hint`/`PrimaryButton`/`DangerButton`）<br>2. `Create`/`Join` 按勾选状态渐进显露加密与旧版字段；文件上限改 MB 单位；Settings 补齐 CAS 缓存显示与一键清理 |
| **P0（底线必做）** | **Wave 2C (Android)** | 1. 替换 Material 3 为 `miuix-ui/preference/icons 0.9.3`（升级 `compose-bom:2026.05.00` + `activity-compose:1.13.0`），移除 `material3`，不引 `miuix-blur`/`material-icons-extended`<br>2. `enableEdgeToEdge()` + 暗色冷启动 `themes.xml` + `ThemeController`（浅/深/纯黑 OLED/跟随系统 + Monet）<br>3. `TopAppBar` 折叠大标题 + 3-Tab `NavigationBar`（剪贴板 / 空间 / 设置）<br>4. 全站零术语 Onboarding（扫码 / 局域网发现 / 粘贴）+ 样式统一的零 `String` `SecretField`<br>5. 首页同步状态 Hero 卡 + 媒体 `MetadataOnly` 下载/真实进度/取消 + 全屏可缩放预览（E2EE 内存解码 + `FLAG_SECURE`）+ 跨页多选底栏<br>6. `QuickSheetActivity` 半屏浮窗（独立 Lease + 只读 snapshot + 底部 8–12 条去重条 + 锁库态）<br>7. Multi-Profile 切换/新增/重命名/`SetEndpoint`/删除 + PR #33 IME `trim()` 焦点优化<br>8. 6 组 HyperOS 设置页（含 Android 14+ 部分照片陷阱检测、OTP 通知/短信开关、省电流量、CAS 清理、诊断页+自检+500 行脱敏日志）+ 中英双语 `strings.xml` |
| **P0（底线必做）** | **Wave 2D (Windows)** | 1. 读注册表 `AppsUseLightTheme` + `DWMWA_USE_IMMERSIVE_DARK_MODE` + `SetWindowTheme(DarkMode_Explorer)` + `WM_CTLCOLOR*` 修复深色模式<br>2. Direct2D 圆角卡片 + 三层 DirectWrite 排版 + 空状态 + 底部状态栏（停止标题栏报错）<br>3. 隐藏 0 选中批量栏 + 解绑 9 等分筛选条 + 消费新版 `desktop.rs` 表单 |
| **P0（底线必做）** | **Wave 2D (macOS)** | 1. `NSVisualEffectView` 毛玻璃面板 + `NSBox` 分组圆角卡 + 全站 SF Symbols 替换纯文字按钮 + 动态菜单栏图标<br>2. 双行卡片 Cell（圆角缩略图）+ 隐藏 0 选中批量栏 + 底部状态条 + 空状态 + 全焦点键盘 `↑↓⏎⎋`<br>3. `Manager.swift` 渐进显露 + 内联 LAN 发现 + 卡片化 QR + MB 单位 + CAS 清理 + Swift 6 `@MainActor` 零告警 |
| **P0（底线必做）** | **Wave 2D (Linux)** | 1. 注入 GTK 4.8+ 安全内联 CSS（无 `color-mix` / 无 blur）自动适配浅深主题<br>2. 富卡片列表项 + `gtk::Stack` 空状态 + `gtk::Revealer` 动态批量栏 + `EventControllerKey` 全键盘导航<br>3. 底部语义状态圆点条 + 消费新版 `desktop.rs` 表单卡片化 + 圆角 QR 框 |
| **P1（高价值亮点）** | **全端** | 1. Android 5 枚精选强调色圆点 + 首页 Hero 卡展开细节动画<br>2. Windows `WM_MOUSEMOVE` 卡片 Hover 态 + `DWMWA_WINDOW_CORNER_PREFERENCE` Win11 圆角<br>3. macOS 二维码实时过期倒计时 +「已安全复制」原位反馈<br>4. Linux Wayland 复制后胶囊提示动画 |

---

### 6.2 极易踩坑的 8 大技术红线

1. **MIUIX 0.9.3 API 变更坑**：不要写旧版 `SuperSwitch` / `SuperArrow` / `SuperDropdown` / `SuperDialog`，0.9.3 已规范为 `SwitchPreference`、`ArrowPreference`、`OverlayDropdownPreference`、`SliderPreference`、`OverlayDialog`、`OverlayBottomSheet`。
2. **Compose 版本错配坑**：引入 `miuix-ui-android:0.9.3` 时必须同步把 `:ui-main` 的 `compose-bom` 升至 `2026.05.00`、`activity-compose` 升至 `1.13.0`，否则会与旧版 `2025.10.01` 在 `LocalOverscrollFactory` / `NavigationEvent` 上编译或运行崩溃。
3. **Android 隔离守卫坑**：`:quick-entry` 和 `:push-fcm` 严禁 import 任何 Compose 或 `top.yukonga.miuix` 类；`QuickSheetTileService` 仅通过 `:app` 注入的回调启动 `:ui-main` 的 `QuickSheetActivity`，且同步更新 `verifyNoCompose` / `verifyIsolation` / `check-android.sh`。
4. **QuickSheet 引擎会话污染坑**：`QuickSheetActivity` 严禁调用 `Native.uiSendAction` / `Native.uiPollPatch` 抢占 `MainActivity` 的 `Running.ui`，必须使用 Wave 1 提供的独立只读 `quickSnapshot` / `waitRevision` / `readItemText` + `EngineLifecycle.Lease`。
5. **E2EE 隐私与内存安全坑**：`SecretField` 必须维持 `EditText -> CharBuffer -> wipeable ByteArray`（不进 Compose `String` 状态、关闭自动填充与内容捕获）；恢复码仅用 `Canvas` 内存绘制；加密空间全程开启 `FLAG_SECURE`（含 `MainActivity`、`QuickSheetActivity`、图片全屏预览），禁止写任何明文缩略图/预览临时文件到磁盘。
6. **Android 14+ 部分照片授权陷阱**：用户点击「选择照片和视频」时，`READ_MEDIA_IMAGES` 为拒绝但 `READ_MEDIA_VISUAL_USER_SELECTED` 为授予，新截屏永远无法触发 `MediaStore`；UI 必须显式检测该组合并弹出温和修复卡片。
7. **Windows 深色模式与体积坑**：不要仅依赖 `GetSysColor`（Win11 深色模式下仍返回白底）；使用 `#[link(name = "dwmapi" / "uxtheme" / "advapi32")]` 轻量 FFI 而非全量开启 `windows` crate 大特性模块，确保 `sc-ui-win.exe < 850 KiB`。
8. **Linux GTK 4.8 CSS 兼容坑**：Debian/Ubuntu LTS 与 `Cargo.toml` 的 `v4_8` 特性不支持 CSS `color-mix()`，写 CSS 必须仅用 `alpha()` 与标准 `@theme_*` 命名色，且在 `GSK_RENDERER=cairo` 下验证零警告零渲染残影。

---

### 6.3 交付前验收检查点（QA & Review Gate）

- [ ] **30 秒开箱实测**：新装客户端从启动到完成「电脑建服务 -> 手机扫码配对 -> 复制文字/图片双向同步」全程无需看文档、界面无 `SPKI` / `epoch` / `Bech32m` / `CAS` / 原始字节数字。
- [ ] **Android MIUIX 完整性**：`:ui-main/build.gradle.kts` 零 `material3`、零 `miuix-blur`、零 `material-icons-extended`；冷启动暗色无白屏闪；浅/深/纯黑 OLED/Monet 切换实时生效并重启持久；中英切换无硬编码漏网文本；APK 签名包 `≤ 11.5 MiB` 且 16 KiB 对齐通过。
- [ ] **QuickSheet 与多档案闭环**：从任意第三方 App 下拉通知栏点开「远端剪贴板」磁贴 -> 浏览最近 8–12 条 -> 点「复制」-> 自动退回原 App 且不入最近任务列表；加密锁库态显示友好解锁卡；多档案切换干净释放旧授权与传输。
- [ ] **Android 渐进权限与诊断**：首次安装进入主界面弹出系统权限框数量 `= 0`；截屏开关准确识别 Android 14+ 部分授权；诊断页一键「剪贴板读写自检」输出明确通过/失败原因，导出 500 行脱敏日志零正文泄漏。
- [ ] **Windows 验收**：Win11 浅色、深色与高对比度三模式标题栏/卡片/输入框/滚动条均无违和白块；空状态、底部状态栏、圆角卡片、隐藏 0 选中批量栏正常；`sc-ui-win.exe < 850 KiB`；`cargo clippy --target x86_64-pc-windows-gnu -- -D warnings` 零警告。
- [ ] **macOS 验收**：浅/深色毛玻璃浮窗、菜单栏图标动态状态、SF Symbols、双行圆角卡片、全焦点键盘 `↑↓⏎⇧⏎⎋` 全部顺滑；`swift build -c release` 与 `.github/scripts/check-macos.sh` 在 Xcode 16 / Swift 6 `@MainActor` 下零告警。
- [ ] **Linux 验收**：`GSK_RENDERER=cairo` 下 Adwaita Light & Dark 均无 CSS 解析警告；`EventControllerKey` 上下键与回车粘贴顺畅；`ldd target/release/sc-ui-linux` 仅依赖系统 GTK4 无新 C 库；`sc-ui-linux < 950 KiB`。

---

# 《上游三仓 UI/UX 用户友好设计精粹与融入增量》

> 本文基于对 **`Jeric-X/SyncClipboard`**（`dev` 分支）、**`Jeric-X/syncclipboard-mobile`**（`main` 分支）与 **`shaklow/syncclipboard-xposed`**（`main` + PR #32 / #33）真实源码的只读深度审计，提炼出最让普通用户“一眼就懂、上手顺手”的体验细节，作为对《v1.2.0 全平台 UI/UX 打磨规范》的直接增补。

---

## 1. 桌面端：借鉴 `Jeric-X/SyncClipboard` 的用户友好精粹

原版桌面端（Avalonia / FluentUI）在多年真实用户打磨中，形成了几处极高性价比的“顺手秘诀”，非常适合轻量移植到我们的 **Windows（Win32/D2D）**、**macOS（AppKit）**、**Linux（GTK4）** 与 **`sc-ui-core`**：

### 1.1 最值得吸收的 6 大顺手细节

| 上游来源（真实代码定位） | 为什么让普通用户觉得“顺手、一眼就懂” | 映射到我们的三端轻量落地 |
| --- | --- | --- |
| **悬停渐显单行快捷操作栏**<br>`RecordControlBar.axaml` + `HistoryWindow.axaml` (`:pointerover`) | 平常列表干干净净只看内容和时间；鼠标滑过某条记录时，右侧才轻柔浮出 **复制 / 粘贴 / 收藏 / 删除**（未下载的媒体显示下载/取消进度环），既不遮挡阅读，又省去右键找菜单。 | **Win (D2D)**：借 `WM_MOUSEMOVE` 命中态在右侧用淡出渐变盖底绘制 3 个微图标（复制/星标/删除）；<br>**macOS**：`NSTrackingArea` 控制 Cell 右侧 SF Symbols 操作簇显隐；<br>**Linux**：`EventControllerMotion` + `gtk::Overlay` 悬停显示 `flat` 图标按钮组。 |
| **按住修饰键浮现 `1–9` 键帽极速粘贴**<br>`HistoryViewModel.QuickAction.cs` + `HistoryKeycapTemplate` | 呼出历史窗后不用挪鼠标也不用连按 6 次方向键：按住 `Alt`（Win/Linux）或 `⌘`/`⌥`（macOS），当前可见前 9 条记录右侧的时间戳瞬间切换成小键帽 `1`–`9`，按数字键直接上屏粘贴；松手恢复清爽界面。 | **三端共用零成本**：Win `WM_SYSKEYDOWN/KEYUP` + D2D 画圆角小键帽；macOS `flagsChanged` 刷新前 9 行尾标；Linux `EventControllerKey` 切换 `.sc-keycap` 标签。 |
| **文件名中间截断（保头保尾）**<br>`HistoryTextBlock TrimMiddle="{Binding IsFileName}"` | 长文件名如 `2027-01-01_product_screenshot_final.png` 若末尾截断会丢掉扩展名；中间截断显示 `2027-01-01_pro…final.png`，用户一眼看清前缀与格式。 | 在 **`crates/sc-ui-core/src/lib.rs`** 增加 10 行 `trim_middle(name, max_chars)` 纯函数，Win/Linux 直接复用，macOS 对文件行 `NSTextField.lineBreakMode = .byTruncatingMiddle`。 |
| **4 秒自动收起的底部轻提示条**<br>`HistoryNotifications.cs` + `FAInfoBar` | 复制成功、连接抖动、批量完成等提示在窗口底部轻柔弹出 4 秒自动消隐（可点 `×` 提前关），不再污染窗口标题栏，也不弹阻断式 `MessageBox`。 | **Win**：D2D 底部 toast 胶囊 + `WM_TIMER` 4 秒消隐；<br>**macOS**：底部 `NSVisualEffectView` / 圆角提示条 + `DispatchWorkItem` 4 秒淡出；<br>**Linux**：`gtk::Revealer` 底部信息条（复用现有 `glib::timeout_add_local_once`）。 |
| **四态托盘图标 + 服务状态悬停提示**<br>`TrayIconBase.cs` (`(isError, isActive)` 2×2 矩阵) | 托盘图标一眼区分「正常在线 / 已暂停（灰化）/ 连接出错（带红点或警示）」，鼠标悬停即显示简洁摘要，不用打开主窗口就知道是不是断连了。 | **macOS**（[main.swift](/home/wztxy/Code/SyncClipboard-rs/platform/macos/Sources/SyncClipboard/main.swift)）按 `Runtime` 切换 SF Symbols（`doc.on.clipboard` / `pause.circle` / `exclamationmark.circle` / `lock.doc`）；Win/Linux 托盘与窗口底栏状态点保持同一套 4 态语义。 |
| **编辑表单顶部内联 `InfoBar` + 即时测试连接**<br>`AccountConfigEditPage.axaml` | 修改地址或连接参数时，报错直接贴在表单顶部（红/黄条），且保存前可一键验证连通性，不用盲猜“到底连没连上”。 | 在 **`sc-ui-core/desktop.rs`** 增加 `Element::Banner` 与 `Command::TestEndpoint`（或复用轻量 `Runtime`/探活反馈），表单校验错误内联置顶显示，三端齐享。 |

### 1.2 坚决不照搬的重型 / 过时设计（严守体积与架构底线）

- ❌ **WebDAV / S3 / Nextcloud 多后端登录表单与 Wi-Fi 自动切换账号规则页**：SyncClipboard-rs 是单一自研 `SyncClip vNext` 引擎 + 邀请码配对，引入这些会破坏开箱即用。
- ❌ **自定义标签栏拖拽排序、独立分类管理弹窗、剪贴板助手插件管线、快捷键黑名单管理器**：会迅速撑破 Win `< 850 KiB` / Linux `< 950 KiB` 体积预算，且对 90% 普通用户属于过度复杂设置。
- ❌ **重型 FluentAvalonia 侧边栏 + 面包屑多级框架**：保持我们紧凑轻量浮窗定位（3 导航页 + 卡片分组），启动快、内存低。

---

## 2. Android 端：融合 `syncclipboard-mobile` 与 `syncclipboard-xposed` 的 MIUIX 精粹

两款上游 Android 客户端各有绝活：**`syncclipboard-mobile`** 胜在“极简防呆与信息清晰度”，**`syncclipboard-xposed`** 胜在“MIUIX 0.9.3 手感、卡片交互与 HyperOS 真机踩坑总结”。两者互补融合如下：

### 2.1 核心模块逐项对比与融合策略

| 模块 | `syncclipboard-mobile` 亮点 | `syncclipboard-xposed`（MIUIX 0.9.3）亮点 | 我们 v1.2.0 的最优融合方案（严守轻量化与 E2EE） |
| --- | --- | --- | --- |
| **首页状态与操作** | 1. **智能隐藏冗余按钮**（`HomeScreen.tsx`：`sameContent` 为真时隐藏多余的上传/复制按钮，显示“已同步”）<br>2. 下拉刷新 + 系统文件/相册选择器快捷上传（无 Root/Shizuku 也能 2 步发图发文件）<br>3. 顶部非阻断红色错误横幅（可一键复制详情） | 1. **`SyncStatusCard.kt` 可展开 Hero 卡**：11dp 呼吸色点 + 粗体大状态 + `详情/收起` 切换；**收起态仍单行露出红色故障摘要**；展开态清爽键值对<br>2. `SyncControlsCard` 提供 `上传文件` 直调 `OpenDocument`（零存储权限！） | 保留我们的**紧凑可展开 Hero 状态卡**，直接融入：<br>• 收起态默认展示错误摘要（无需展开就能看到断连/权限异常）<br>• 快捷动作增加 **「传图片/文件」**（调系统 `OpenDocument` -> `submitFd`，零存储权限、对无 Root 普通用户极度友好！）<br>• 当本机与远端摘要一致且无报错时，自动弱化冗余上传提示为柔和“已同步”胶囊。 |
| **历史列表交互** | 1. 元数据行使用 **等宽数字（tabular-nums）**，时间、大小、下载百分比跳动不晃眼<br>2. 图片网格角标显示云端待下载图标与实时百分比胶囊 | 1. **点击卡片直接原位平滑展开全文**（`animateContentSize` 3 行 ↔ 全文），无需跳转弹窗<br>2. **元数据行右侧自带「复制」小按钮**，1 点即复制<br>3. **左滑删除 / 右滑收藏**（`SwipeableHistoryCard`，带 `|offsetX| < 1f` 防按压露红边细节！）<br>4. **全屏图片缩放 `Dialog`**（`detectTransformGestures` + 边界钳制 `clampPan`，关闭不丢失列表滚动位） | 全部轻量吸收进 `:ui-main` `History`：<br>• 列表卡片点击原位展开全文 + 右下角 1 键 `复制` 按钮<br>• 普通空间支持 **右滑收藏（主题色）/ 左滑移入回收站（红色）**，多选态与加密空间自动禁用滑动<br>• `fontFeatureSettings = "tnum"` 统一用于时间/体积/进度百分比<br>• 点击图片弹出无布局抖动的全屏捏合缩放 `Dialog`（E2EE 全程内存解码 + `FLAG_SECURE`）。 |
| **远端剪贴板半屏浮窗（PR #32）** | — | `QuickClipboardSheetActivity.kt` 完整打磨：<br>• `disableWindowTransition()` 消除系统转场闪烁<br>• 顶部 `36×4dp` 拖拽把手 + 下拉阈值关闭 + 标题栏 3 按钮（刷新 / 打开主应用 / 关闭）<br>• **按内容类型自适应 `QuickActionTile`**（文本显示 2 枚宽按钮「复制(主)/分享」；图片与文件显示 4 枚等宽圆角图标块「复制/分享/保存/打开」，下载中自动降透明度禁用）<br>• 底部 `RecentItemChip` 横向胶囊带图标与激活描边 | 100% 吸收这套成熟的浮窗交互与视觉节奏，同时严格换成我们的 **纯 `MiuixIcons`（零 `material-icons-extended`）** 与 **独立 `EngineLifecycle.Lease` + 只读 `quickSnapshot` / `waitRevision` / `FETCH_JOBS`**（绝不碰 `Running.ui`），并补齐加密空间锁定态友好解锁卡片。 |
| **地址编辑与 IME 适配（PR #33）** | 1. **保存前未保存更改二次提醒**（`confirmUnsavedChanges`）<br>2. **连接测试即时报错原文展示**（区分超时与网络不可达） | **`ServerConfigActivity.kt` HyperOS 键盘铁律**：<br>• 绝不在外层用 `imePadding()` 硬裁切（HyperOS 切密码键盘时 `ime` 瞬时归零会导致黑边闪烁与滚回顶部！）<br>• 改用全屏无裁切 `LazyColumn` + **防抖动画 `contentPadding.bottom`** + `BringIntoViewRequester`<br>• 普通文本框改用 **`TextFieldState` (`rememberTextFieldState` + `TextFieldLineLimits.SingleLine`)** 根治中文输入法光标回跳<br>• 所有 URL/地址字段保存前 `.trim()` + 集成 **「测试连接」** 按钮 | 全量吸收 PR #33 的 **防抖 `contentPadding.bottom` + `BringIntoViewRequester` + `TextFieldState` + `.trim()`** 到我们的 Onboarding、修改地址（`SetEndpoint`）与策略表单中；在修改服务器地址弹窗增加 **「测试连接」** 按钮（即时展示延迟或错误原因）；E2EE 口令框继续严守 `SecretField` 零 Kotlin `String` 内存擦除底线。 |
| **主题与外观设置** | 直观的强调色圆点预览（`AccentPicker`）+ 主题模式分组 | `ThemeSettingsActivity.kt`：`AnimatedVisibility` 渐进折叠 Monet 进阶项（关掉动态取色时自动隐藏种子色与风格），设置主入口用 `themeSummary()` 一句话概括当前主题（如「跟随系统 · 动态取色」） | 采用 **4 档模式（跟随系统 / 浅色 / 深色 / 纯黑 OLED）+ Monet 开关 + 5 枚直观色彩圆点预览**（不把 9 种 `ThemePaletteStyle` 和 `Spec2021/2025` 极客枚举堆给普通用户！），入口行显示一句话摘要。 |
| **诊断与日志页** | 清晰的权限状态体检清单（逐项绿勾/去授权） | `LogActivity.kt`：顶部横向过滤胶囊（来源 / 日志级别）+ 关键词实时搜索 + 倒序等宽日志卡片 + 一键清空/导出 | 合并为一个超实用的 **「状态与脱敏诊断」页**：顶部逐项权限健康检查（通知/后台通道/截屏相册完整性/验证码监听）+ 一键 **「剪贴板读写自检」** + 带级别筛选与搜索的 500 行脱敏日志卡与导出。 |

### 2.2 坚决不照搬的红线（守住体积、流畅度与架构纯净）

- ❌ **不引入 `miuix-blur`、`component/liquid/*` 液态玻璃着色器与自定义悬浮拖拽底栏（`FloatingBottomBar.kt`）**：避免 AGSL 着色器开销、低端机掉帧与 Android 9–11 视觉割裂；使用 MIUIX 0.9.3 原生 `NavigationBar` 足够精致、零帧率风险。
- ❌ **不引入 `material-icons-extended` 与 `androidx.compose.material3`**（`shaklow` 仓同时引了两者导致体积偏大）：全部统一到 `miuix-icons-android:0.9.3`（156 枚图标已核验齐备），确保签名 `arm64-v8a` APK 稳守 `≤ 11.5 MiB`。
- ❌ **不在 `targetSdk 36` 下申请 `ACCESS_LOCAL_NETWORK`**（`shaklow` 仓因针对 Android 17 特例请求了该权限，而 ADR-10 已锁定 `targetSdk 36` 声明该权限反而破坏 Android 17 隐式局域网兼容）。
- ❌ **不将任何图片缩略图/预览以明文形式写入磁盘缓存**（`shaklow` 仓写 `previewCache` 文件；我们在加密空间严守 100% 内存解码 + `FLAG_SECURE` + `bytes.fill(0)`）。

---

## 3. 最终融合改动点清单（可直接合入 Wave 2C / Wave 2D 实现）

按用户感知优先级排序的 **14 条精炼增量**，每条均标明来源、收益与轻量实现方式：

| # | 优先级 | 归属 | 借鉴自 | 为什么对普通用户友好 | 我们的轻量落地方式 |
| --- | --- | --- | --- | --- | --- |
| **1** | **P0** | Wave 2C (Android) | `xposed` PR #33 (`ServerConfigActivity`) | 彻底消灭小米/安卓切换输入法时的黑边闪烁、滚回顶部和中文输入光标乱跳 | 普通输入框统一用 Compose `TextFieldState` + `SingleLine` + `.trim()`；表单页改全屏 `LazyColumn` + 防抖动画 `contentPadding.bottom` + `BringIntoViewRequester`（替代外层硬裁切 `imePadding()`）。 |
| **2** | **P0** | Wave 2C (Android) | `xposed` (`SyncStatusCard`) | 一眼看懂同步是正常、省电暂停还是出错，不必点进二级页才发现断连 | 首页顶部 Hero 状态卡采用 11dp 语义呼吸点 + `详情/收起` 折叠；**收起态保留一行红色异常摘要**，展开呈现键值对明细。 |
| **3** | **P0** | Wave 2C (Android) | `xposed` PR #32 (`QuickClipboardSheetActivity`) | 下拉磁贴弹出半屏浮窗零闪屏，按文本/图片/文件给出最顺手的 2 键或 4 键大块按钮 | `QuickSheetActivity` 禁用系统转场动画由 Compose 驱动滑入；顶部 36×4dp 下拉关闭把手 + 刷新/主界面/关闭按钮；文本 2 块（复制/分享）、媒体 4 块（复制/分享/保存/打开）+ 底部横向去重胶囊条。 |
| **4** | **P0** | Wave 2C (Android) | `xposed` (`HistoryActivity`) | 看长文本不用跳弹窗、复制只需点一下、收藏和删除一划搞定 | 列表卡片点击 `animateContentSize` 原位展开全文；底行右侧自带 1 键 `复制` 按钮；普通空间支持右滑收藏 / 左滑删进回收站（`|offsetX| < 1f` 隐藏底色防露边）；大图走不改列表位置的 `Dialog` 捏合缩放。 |
| **5** | **P0** | Wave 2C (Android) | `mobile` (`HomeScreen`) + `xposed` (`SyncControlsCard`) | 没 Root/Shizuku 的普通手机用户，也能 2 步把相册照片或文档传到电脑 | 首页 Hero 快捷区 / 顶栏增加「传文件/图片」按钮，直调系统 `OpenDocument`（零存储权限）流式走 `Native.submitFd`。 |
| **6** | **P0** | Wave 2D (Win/Mac/Linux) | `SyncClipboard` (`RecordControlBar` + `HistoryWindow`) | 平时列表清爽专注阅读，鼠标划到哪条再浮出复制/星标/删除按钮 | Win（D2D 悬停绘制右侧渐变遮罩+3 图标）、macOS（`NSTrackingArea` 切换 SF Symbols 按钮簇）、Linux（`EventControllerMotion` + `Overlay` 显隐）统一实现悬停行操作。 |
| **7** | **P0** | Wave 2D (`sc-ui-core` + 桌面三端) | `SyncClipboard` (`HistoryNotifications`) | 复制/出错反馈自然温和，不再被窗口标题栏截断，也不打断键盘流 | 三端底部常驻 4 秒自动消隐的轻提示条（Win D2D / macOS 圆角条 / Linux `Revealer`），彻底停止往窗口标题栏塞报错。 |
| **8** | **P0** | Wave 2D (`sc-ui-core` + 桌面三端) | `SyncClipboard` (`HistoryTextBlock`) | 长文件名永远能看见后缀格式（如 `.pdf` / `.png`），不再变成一串省略号 | `sc-ui-core` 新增 `trim_middle()` 用于文件类条目展示；macOS 文件行直接启用 `.byTruncatingMiddle`。 |
| **9** | **P0** | Wave 2C + 2D (全端) | `xposed` (`ServerConfigActivity`) + `mobile` (`ServerEditorScreen`) | 改完服务器地址点一下「测试连接」立刻知道通不通、错在哪，告别盲猜 | Android `SetEndpoint` 弹窗与桌面服务配置页增加即时「测试连接」按钮，内联返回延迟（`已连通 · 14 ms`）或人话失败原因；表单未保存离开时温和提示。 |
| **10** | **P1** | Wave 2D (Win/Mac/Linux) | `SyncClipboard` (`HistoryViewModel.QuickAction`) | 键盘党神技：按住修饰键看 `1–9` 键帽一秒粘贴，手不离键盘 | 历史窗按住 `Alt`（Win/Linux）或 `⌘`/`⌥`（macOS）时，前 9 条可见记录右侧时间切换为数字键帽 `1`–`9`，按数字即粘贴。 |
| **11** | **P1** | Wave 2C + 2D (Android + macOS) | `SyncClipboard` (`TrayIconBase`) + `mobile` (`HomeScreen`) | 不点开主页面就知道同步正常/暂停/出错；本机和远端一致时不出现多余按钮 | macOS 菜单栏图标按 4 态自动切换 SF Symbol；Android 首页与远端摘要一致时将上传态柔和显示为「已同步」。 |
| **12** | **P1** | Wave 2C (Android) | `mobile` (`HistoryListItem`) | 时间、文件大小和下载百分比数字等宽不左右抖动，阅读更稳重 | 所有时间戳、MB 体积与下载百分比文本开启 `fontFeatureSettings = "tnum"`（tabular-nums）；图片网格未下载项在右下角显示云下载角标与百分比胶囊。 |
| **13** | **P1** | Wave 2C (Android) | `xposed` (`LogActivity`) + `mobile` (`PermissionsSettings`) | 出了问题不用翻整屏天书日志，一页看清哪个权限没开、一键搜错并导出 | 「状态与脱敏诊断」页顶部放权限体检绿勾清单 + 一键「剪贴板读写自检」；下方 500 行脱敏日志提供「级别筛选胶囊 + 关键词搜索 + 导出」。 |
| **14** | **P1** | Wave 2C (Android) | `xposed` (`ThemeSettingsActivity`) + `mobile` (`AccentPicker`) | 主题设置简单直观不让人懵，关闭动态取色时界面自动干净折叠 | 外观页采用 4 档模式（跟随系统/浅色/深色/纯黑 OLED）+ Monet 开关 + `AnimatedVisibility` 折叠的 5 枚色彩圆点，入口处以 `themeSummary` 一句话展示当前外观。 |

---

> **一句话给用户的总结**：我们把原版桌面端最爽的 **悬停快捷按钮 + `1–9` 键帽秒贴 + 4 秒底部轻提示 + 文件名保后缀截断**，以及原版移动/MIUIX 端最顺手的 **可展开异常状态卡 + 列表点击展开/左右滑收藏删除 + 零权限选文件上传 + PR #32 半屏浮窗 + PR #33 零闪黑边输入法修复 + 即时测试连接** 全部轻量吸纳进来；同时坚决砍掉多后端表单、液态玻璃重着色器和冗余图标库，把 **“开箱 30 秒顺手好用”** 与 **“零冗余极速轻量”** 真正做到兼得。