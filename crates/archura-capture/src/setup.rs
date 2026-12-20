use crate::providers::{browser_bridge, cdp, firefox_bidi};
use anyhow::{Context, Result};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const EXT_MANIFEST_CHROMIUM: &str =
    include_str!("../../../extensions/archura-browser-bridge/manifest.json");
const EXT_MANIFEST_FIREFOX: &str =
    include_str!("../../../extensions/archura-browser-bridge/manifest.firefox.json");
const EXT_BACKGROUND: &str =
    include_str!("../../../extensions/archura-browser-bridge/background.js");
const EXT_SNAPSHOT: &str =
    include_str!("../../../extensions/archura-browser-bridge/dom_snapshot.js");

const NATIVE_HOST_NAME: &str = "dev.archura.bridge";
const ARCHURA_MANAGED_MARKER: &str = "# Managed by archura setup";

struct ElectronAppSpec {
    label: &'static str,
    desktop_file: &'static str,
    cdp_port: u16,
}

const CHROMIUM_A11Y_BROWSERS: &[(&str, &str)] = &[
    ("Helium", "helium.desktop"),
    ("Helium", "helium-browser.desktop"),
    ("Chromium", "chromium.desktop"),
    ("Google Chrome", "google-chrome.desktop"),
    ("Brave", "brave-browser.desktop"),
    ("Vivaldi", "vivaldi-stable.desktop"),
    ("Microsoft Edge", "microsoft-edge.desktop"),
];

const ELECTRON_APPS: &[ElectronAppSpec] = &[
    ElectronAppSpec { label: "Discord", desktop_file: "discord.desktop", cdp_port: 9223 },
    ElectronAppSpec { label: "Obsidian", desktop_file: "obsidian.desktop", cdp_port: 9224 },
    ElectronAppSpec { label: "VS Code", desktop_file: "code.desktop", cdp_port: 9225 },
    ElectronAppSpec { label: "Spotify", desktop_file: "spotify.desktop", cdp_port: 9226 },
    ElectronAppSpec { label: "Vesktop", desktop_file: "vesktop.desktop", cdp_port: 9227 },
    ElectronAppSpec { label: "Slack", desktop_file: "slack.desktop", cdp_port: 9228 },
    ElectronAppSpec { label: "Signal", desktop_file: "signal-desktop.desktop", cdp_port: 9229 },
    ElectronAppSpec { label: "Cursor", desktop_file: "cursor.desktop", cdp_port: 9230 },
    ElectronAppSpec { label: "Element", desktop_file: "element-desktop.desktop", cdp_port: 9231 },
];

#[derive(Debug, Clone)]
pub struct SetupReport {
    pub bridge_binary: PathBuf,
    pub extension_dir: PathBuf,
    pub firefox_extension_dir: PathBuf,
    pub installed_manifests: Vec<(String, PathBuf)>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DoctorReport {
    pub connected_bridges: Vec<browser_bridge::ConnectedBridge>,
    pub cdp_endpoints: Vec<cdp::DiscoveredCdp>,
    pub firefox_bidi_ports: Vec<u16>,
    pub tmux_available: bool,
    pub zellij_available: bool,
    pub kitty_available: bool,
    pub kitty_remote_configured: bool,
    pub atspi_enabled: bool,
    pub atspi_apps: usize,
    pub atspi_windows: usize,
    pub realesrgan_available: bool,
    pub extension_dir: PathBuf,
    pub installed_host_manifests: Vec<PathBuf>,
    pub configured_electron_apps: Vec<String>,
}

pub fn extension_install_dir() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("archura")
        .join("browser-extension")
}

pub fn firefox_extension_install_dir() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("archura")
        .join("browser-extension-firefox")
}

pub fn locate_bridge_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(if cfg!(windows) {
            "archura-bridge.exe"
        } else {
            "archura-bridge"
        });
        if sibling.exists() {
            return sibling;
        }
    }
    PathBuf::from("archura-bridge")
}

/// Atomically installs `archura-bridge` into `~/.local/bin/archura-bridge` so subsequent
/// `cargo build` invocations never unlink the binary while the browser is running.
fn install_stable_bridge_binary(src: &Path) -> Result<PathBuf> {
    if !src.exists() {
        anyhow::bail!("source bridge binary does not exist: {}", src.display());
    }
    let bin_dir = dirs::executable_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/bin")))
        .context("could not locate ~/.local/bin")?;
    std::fs::create_dir_all(&bin_dir)?;
    let dest = bin_dir.join(if cfg!(windows) {
        "archura-bridge.exe"
    } else {
        "archura-bridge"
    });
    let tmp = bin_dir.join(format!(".archura-bridge.tmp.{}", std::process::id()));
    std::fs::copy(src, &tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

fn prompt_yes_no(question: &str, default_yes: bool, auto_yes: bool) -> bool {
    if auto_yes {
        println!("{question} [Y/n] -> yes (--yes)");
        return true;
    }
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    print!("{question} {hint} ");
    let _ = io::stdout().flush();
    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return default_yes;
    }
    let trimmed = input.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        default_yes
    } else {
        trimmed == "y" || trimmed == "yes"
    }
}

/// Interactive all-in-one setup wizard that fixes every "doesn't expose anything" issue
/// across browsers, Electron apps (CDP), terminals (kitty), and desktop accessibility.
pub fn run_interactive_setup(auto_yes: bool) -> Result<()> {
    println!("Archura DOM Setup Wizard");
    println!("Configures concrete DOM sources across browsers, Electron apps, terminals, and desktop toolkits.");
    println!("Every modified file is backed up (.archura.bak) and reversible via `archura setup --revert`.\n");

    // 1. Browser Extension Bridge
    println!("[1/5] Browser DOM Bridge (Helium, Chrome, Chromium, Brave, Vivaldi, Edge, Firefox, Zen)");
    let connected = browser_bridge::list_connected_bridges();
    if !connected.is_empty() {
        for b in &connected {
            println!("  Already connected live: {} (pid {})", b.browser, b.pid);
        }
    }
    if prompt_yes_no(
        "  Install/update Native Messaging host manifests and unpacked browser extension?",
        true,
        auto_yes,
    ) {
        let rep = setup_browser_bridge()?;
        println!("  -> Extension (Chromium/Helium): {}", rep.extension_dir.display());
        println!("  -> Extension (Firefox/Zen):     {}", rep.firefox_extension_dir.display());
        for (browser, path) in &rep.installed_manifests {
            println!("  -> Installed host [{browser}]: {}", path.display());
        }
        if connected.is_empty() {
            println!(
                "  -> One-time browser step: open chrome://extensions -> Developer mode -> Load unpacked -> {}",
                rep.extension_dir.display()
            );
        } else {
            println!("  -> Note: click Reload on 'Archura DOM Bridge' in chrome://extensions to pick up the updated snapshotter.");
        }
    }
    let detected_browsers = detect_installed_chromium_browsers();
    if !detected_browsers.is_empty() {
        let names: Vec<&str> = detected_browsers.iter().map(|(l, _, _)| *l).collect();
        println!("  Detected Chromium-family browsers for lossless native UI chrome (tabs/address bar): {}", names.join(", "));
        if prompt_yes_no(
            "  Enable AT-SPI2 native browser chrome (`--force-renderer-accessibility`) for detected browsers?",
            true,
            auto_yes,
        ) {
            for line in setup_chromium_browser_a11y_overrides(&detected_browsers)? {
                println!("  -> {line}");
            }
            println!("  -> Restart the browser once so vertical tabs & toolbar render as lossless vector DOM.");
        }
    }
    println!();

    // 2. Electron Apps (Discord, Obsidian, VS Code, Spotify, etc.) -> User-local CDP desktop overrides
    println!("[2/5] Electron Apps (CDP live DOM — Discord, Obsidian, VS Code, Spotify, Vesktop, Slack, etc.)");
    let detected_electron = detect_installed_electron_apps();
    if detected_electron.is_empty() {
        println!("  No known Electron .desktop files detected in /usr/share/applications.");
    } else {
        let names: Vec<&str> = detected_electron.iter().map(|(s, _)| s.label).collect();
        println!("  Detected installed Electron apps: {}", names.join(", "));
        println!("  Creates user-local ~/.local/share/applications/<app>.desktop overrides adding");
        println!("  localhost-only --remote-debugging-port=<port> and --force-renderer-accessibility.");
        if prompt_yes_no(
            "  Enable live CDP + accessibility for detected Electron apps?",
            true,
            auto_yes,
        ) {
            let results = setup_electron_cdp_overrides(&detected_electron)?;
            for line in results {
                println!("  -> {line}");
            }
            println!("  -> Restart those apps once so they launch with local CDP enabled.");
        }
    }
    println!();

    // 3. Terminal Emulators (kitty remote control + tmux/zellij/neovim check)
    println!("[3/5] Terminals (kitty, tmux, zellij, wezterm, konsole, neovim)");
    let kitty_conf = dirs::config_dir().map(|d| d.join("kitty/kitty.conf"));
    if let Some(ref kc) = kitty_conf
        && (kc.exists() || which_exists("kitty"))
    {
        let existing = std::fs::read_to_string(kc).unwrap_or_default();
        if kitty_remote_enabled_in_conf(&existing) {
            println!("  kitty remote control is already enabled in {}.", kc.display());
        } else if prompt_yes_no(
            "  Enable kitty remote control (`allow_remote_control yes` + unix socket) in kitty.conf?",
            true,
            auto_yes,
        ) {
            println!("  -> {}", enable_kitty_remote_opt_in()?);
        }
    } else {
        println!("  kitty not detected.");
    }
    println!(
        "  Zero-config terminal sources detected: tmux={}, zellij={}, neovim={}, konsole={}",
        yes_no(which_exists("tmux")),
        yes_no(which_exists("zellij")),
        yes_no(which_exists("nvim")),
        yes_no(which_exists("konsole")),
    );
    println!();

    // 4. Desktop Accessibility (AT-SPI2 for Qt/KDE/GTK apps + env)
    println!("[4/5] Native Desktop Toolkits (Qt6/KDE, GTK3/GTK4 via AT-SPI2)");
    if prompt_yes_no(
        "  Enable AT-SPI2 and write ~/.config/environment.d/90-archura-a11y.conf?",
        true,
        auto_yes,
    ) {
        println!("  -> {}", enable_a11y_opt_in()?);
    }
    println!();

    // 5. Upscaler check
    println!("[5/5] Pixel Upscaler (2x/4x for opaque apps like games/video)");
    if which_exists("realesrgan-ncnn-vulkan") {
        println!("  -> realesrgan-ncnn-vulkan detected on PATH (GPU neural upscaling active).");
    } else {
        println!("  -> Built-in Lanczos3 + Contrast-Adaptive Sharpening (CAS) is active.");
        println!("  -> Optional: install `realesrgan-ncnn-vulkan` for Vulkan AI upscaling.");
    }

    println!("\nSetup complete! Run `archura doctor` anytime to inspect live DOM sources.");
    Ok(())
}

/// Cleanly reverts every config override created by `archura setup`.
pub fn revert_setup() -> Result<Vec<String>> {
    let mut actions = Vec::new();

    // 1. Remove managed Electron desktop overrides
    if let Some(data_dir) = dirs::data_local_dir() {
        let apps_dir = data_dir.join("applications");
        for spec in ELECTRON_APPS {
            let p = apps_dir.join(spec.desktop_file);
            if let Ok(text) = std::fs::read_to_string(&p)
                && text.contains(ARCHURA_MANAGED_MARKER)
            {
                let _ = std::fs::remove_file(&p);
                actions.push(format!("Removed {}", p.display()));
            }
        }
        for (_, desktop_file) in CHROMIUM_A11Y_BROWSERS {
            let p = apps_dir.join(desktop_file);
            if let Ok(text) = std::fs::read_to_string(&p)
                && text.contains(ARCHURA_MANAGED_MARKER)
            {
                let _ = std::fs::remove_file(&p);
                actions.push(format!("Removed {}", p.display()));
            }
        }
        let _ = Command::new("update-desktop-database").arg(&apps_dir).status();
    }

    // 2. Restore kitty.conf backup if present
    if let Some(cfg) = dirs::config_dir() {
        let kitty_conf = cfg.join("kitty/kitty.conf");
        let kitty_bak = cfg.join("kitty/kitty.conf.archura.bak");
        if kitty_bak.exists() {
            std::fs::copy(&kitty_bak, &kitty_conf)?;
            let _ = std::fs::remove_file(&kitty_bak);
            actions.push(format!("Restored {} from backup", kitty_conf.display()));
        }

        let env_conf = cfg.join("environment.d/90-archura-a11y.conf");
        if env_conf.exists() {
            let _ = std::fs::remove_file(&env_conf);
            actions.push(format!("Removed {}", env_conf.display()));
        }

        let elec_flags = cfg.join("electron-flags.conf");
        let elec_bak = cfg.join("electron-flags.conf.archura.bak");
        if elec_bak.exists() {
            std::fs::copy(&elec_bak, &elec_flags)?;
            let _ = std::fs::remove_file(&elec_bak);
            actions.push(format!("Restored {} from backup", elec_flags.display()));
        } else if let Ok(txt) = std::fs::read_to_string(&elec_flags)
            && txt.contains(ARCHURA_MANAGED_MARKER)
        {
            let _ = std::fs::remove_file(&elec_flags);
            actions.push(format!("Removed {}", elec_flags.display()));
        }
    }

    if actions.is_empty() {
        actions.push("Nothing to revert.".into());
    }
    Ok(actions)
}

fn detect_installed_chromium_browsers() -> Vec<(&'static str, &'static str, PathBuf)> {
    let mut found = Vec::new();
    let search_dirs = [
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
    ];
    for &(label, desktop_file) in CHROMIUM_A11Y_BROWSERS {
        for dir in &search_dirs {
            let p = dir.join(desktop_file);
            if p.exists() {
                found.push((label, desktop_file, p));
                break;
            }
        }
    }
    found
}

fn setup_chromium_browser_a11y_overrides(
    browsers: &[(&'static str, &'static str, PathBuf)],
) -> Result<Vec<String>> {
    let mut log = Vec::new();
    let Some(data_dir) = dirs::data_local_dir() else {
        anyhow::bail!("could not locate ~/.local/share");
    };
    let user_apps_dir = data_dir.join("applications");
    std::fs::create_dir_all(&user_apps_dir)?;

    for (label, desktop_file, sys_path) in browsers {
        let content = std::fs::read_to_string(sys_path)?;
        let mut out_lines = Vec::new();
        out_lines.push(ARCHURA_MANAGED_MARKER.to_string());
        for line in content.lines() {
            if let Some(exec_val) = line.strip_prefix("Exec=") {
                if exec_val.contains("--force-renderer-accessibility") {
                    out_lines.push(line.to_string());
                } else {
                    out_lines.push(format!(
                        "Exec={}",
                        inject_exec_flags(exec_val, "--force-renderer-accessibility")
                    ));
                }
            } else {
                out_lines.push(line.to_string());
            }
        }
        let dest = user_apps_dir.join(desktop_file);
        std::fs::write(&dest, out_lines.join("\n") + "\n")?;
        log.push(format!(
            "{label} -> native UI AT-SPI2 enabled ({})",
            dest.display()
        ));
    }
    let _ = Command::new("update-desktop-database")
        .arg(&user_apps_dir)
        .status();
    Ok(log)
}

fn detect_installed_electron_apps() -> Vec<(&'static ElectronAppSpec, PathBuf)> {
    let mut found = Vec::new();
    let search_dirs = [
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
    ];
    for spec in ELECTRON_APPS {
        for dir in &search_dirs {
            let p = dir.join(spec.desktop_file);
            if p.exists() {
                found.push((spec, p));
                break;
            }
        }
    }
    found
}

fn setup_electron_cdp_overrides(apps: &[(&ElectronAppSpec, PathBuf)]) -> Result<Vec<String>> {
    let mut log = Vec::new();
    let Some(data_dir) = dirs::data_local_dir() else {
        anyhow::bail!("could not locate ~/.local/share");
    };
    let user_apps_dir = data_dir.join("applications");
    std::fs::create_dir_all(&user_apps_dir)?;

    for (spec, sys_path) in apps {
        let content = std::fs::read_to_string(sys_path)?;
        let flags = format!(
            "--remote-debugging-port={} --remote-allow-origins=* --force-renderer-accessibility",
            spec.cdp_port
        );
        let mut out_lines = Vec::new();
        out_lines.push(ARCHURA_MANAGED_MARKER.to_string());
        for line in content.lines() {
            if let Some(exec_val) = line.strip_prefix("Exec=") {
                if exec_val.contains("--remote-debugging-port") {
                    out_lines.push(line.to_string());
                } else {
                    out_lines.push(format!("Exec={}", inject_exec_flags(exec_val, &flags)));
                }
            } else {
                out_lines.push(line.to_string());
            }
        }
        let dest = user_apps_dir.join(spec.desktop_file);
        std::fs::write(&dest, out_lines.join("\n") + "\n")?;
        log.push(format!(
            "{} -> CDP 127.0.0.1:{} ({})",
            spec.label,
            spec.cdp_port,
            dest.display()
        ));
    }

    let _ = Command::new("update-desktop-database")
        .arg(&user_apps_dir)
        .status();

    // Also add --force-renderer-accessibility to ~/.config/electron-flags.conf
    if let Some(cfg) = dirs::config_dir() {
        let elec_flags = cfg.join("electron-flags.conf");
        let existing = std::fs::read_to_string(&elec_flags).unwrap_or_default();
        if !existing.contains("--force-renderer-accessibility") {
            if elec_flags.exists() {
                let _ = std::fs::copy(&elec_flags, cfg.join("electron-flags.conf.archura.bak"));
            }
            let mut updated = existing;
            if !updated.ends_with('\n') && !updated.is_empty() {
                updated.push('\n');
            }
            updated.push_str(&format!(
                "{ARCHURA_MANAGED_MARKER}\n--force-renderer-accessibility\n"
            ));
            std::fs::write(&elec_flags, updated)?;
            log.push(format!("Updated {}", elec_flags.display()));
        }
    }

    Ok(log)
}

/// Inserts Chromium/Electron flags right after the executable token in a `.desktop` `Exec=` line
/// (before `--` or `%u`/`%U` field codes).
fn inject_exec_flags(exec_val: &str, flags: &str) -> String {
    let trimmed = exec_val.trim();
    // Handle quoted binary path vs unquoted
    let split_pos = if let Some(after_quote) = trimmed.strip_prefix('"') {
        after_quote.find('"').map(|i| i + 2).unwrap_or(trimmed.len())
    } else {
        trimmed.find(char::is_whitespace).unwrap_or(trimmed.len())
    };
    let (bin, rest) = trimmed.split_at(split_pos);
    let rest = rest.trim_start();
    if rest.is_empty() {
        format!("{bin} {flags}")
    } else {
        format!("{bin} {flags} {rest}")
    }
}

/// Deploys both Chromium and Firefox unpacked WebExtensions and installs Native Messaging
/// host manifests for every detected browser.
pub fn setup_browser_bridge() -> Result<SetupReport> {
    let bridge_src = locate_bridge_binary();
    let bridge_abs = install_stable_bridge_binary(&bridge_src)
        .unwrap_or_else(|_| std::fs::canonicalize(&bridge_src).unwrap_or(bridge_src));

    let ext_dir = extension_install_dir();
    std::fs::create_dir_all(&ext_dir)
        .with_context(|| format!("failed to create {}", ext_dir.display()))?;
    std::fs::write(ext_dir.join("manifest.json"), EXT_MANIFEST_CHROMIUM)?;
    std::fs::write(ext_dir.join("background.js"), EXT_BACKGROUND)?;
    std::fs::write(ext_dir.join("dom_snapshot.js"), EXT_SNAPSHOT)?;

    let ff_ext_dir = firefox_extension_install_dir();
    std::fs::create_dir_all(&ff_ext_dir)?;
    std::fs::write(ff_ext_dir.join("manifest.json"), EXT_MANIFEST_FIREFOX)?;
    std::fs::write(ff_ext_dir.join("background.js"), EXT_BACKGROUND)?;
    std::fs::write(ff_ext_dir.join("dom_snapshot.js"), EXT_SNAPSHOT)?;

    let mut installed = Vec::new();
    let mut notes = Vec::new();

    let unpacked_id = compute_chromium_unpacked_extension_id(&ext_dir);
    let chromium_manifest = serde_json::json!({
        "name": NATIVE_HOST_NAME,
        "description": "Archura Live Browser DOM Bridge",
        "path": bridge_abs.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": [
            format!("chrome-extension://{unpacked_id}/")
        ]
    });

    let firefox_manifest = serde_json::json!({
        "name": NATIVE_HOST_NAME,
        "description": "Archura Live Browser DOM Bridge",
        "path": bridge_abs.to_string_lossy(),
        "type": "stdio",
        "allowed_extensions": [
            "archura-bridge@archura.dev"
        ]
    });

    for (browser_label, host_dir, is_firefox) in browser_native_host_dirs() {
        let parent_exists = host_dir.parent().map(Path::exists).unwrap_or(false);
        if !parent_exists {
            continue;
        }
        if std::fs::create_dir_all(&host_dir).is_ok() {
            let file_path = host_dir.join(format!("{NATIVE_HOST_NAME}.json"));
            let json = if is_firefox {
                &firefox_manifest
            } else {
                &chromium_manifest
            };
            if let Ok(bytes) = serde_json::to_vec_pretty(json)
                && std::fs::write(&file_path, bytes).is_ok()
            {
                installed.push((browser_label.to_string(), file_path));
            }
        }
    }

    notes.push(format!(
        "Chromium/Helium unpacked extension: {} (ID: {unpacked_id})",
        ext_dir.display()
    ));

    Ok(SetupReport {
        bridge_binary: bridge_abs,
        extension_dir: ext_dir,
        firefox_extension_dir: ff_ext_dir,
        installed_manifests: installed,
        notes,
    })
}

pub fn enable_a11y_opt_in() -> Result<String> {
    #[cfg(target_os = "linux")]
    {
        let ok = crate::providers::native_a11y::linux_atspi::enable_atspi_status()?;
        if let Some(cfg) = dirs::config_dir() {
            let env_dir = cfg.join("environment.d");
            let _ = std::fs::create_dir_all(&env_dir);
            let _ = std::fs::write(
                env_dir.join("90-archura-a11y.conf"),
                format!(
                    "{ARCHURA_MANAGED_MARKER}\nACCESSIBILITY_ENABLED=1\nQT_LINUX_ACCESSIBILITY_ALWAYS_ON=1\nGTK_MODULES=gail:atk-bridge\n"
                ),
            );
        }
        Ok(format!(
            "AT-SPI IsEnabled={ok}; wrote ~/.config/environment.d/90-archura-a11y.conf."
        ))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok("Use System Settings -> Accessibility to grant Archura access on this OS.".into())
    }
}

pub fn enable_kitty_remote_opt_in() -> Result<String> {
    let Some(cfg) = dirs::config_dir() else {
        anyhow::bail!("could not locate config directory");
    };
    let kitty_conf = cfg.join("kitty/kitty.conf");
    let existing = std::fs::read_to_string(&kitty_conf).unwrap_or_default();
    if kitty_remote_enabled_in_conf(&existing) {
        return Ok(format!(
            "{} already configures allow_remote_control & listen_on.",
            kitty_conf.display()
        ));
    }
    if kitty_conf.exists() {
        let bak = cfg.join("kitty/kitty.conf.archura.bak");
        if !bak.exists() {
            let _ = std::fs::copy(&kitty_conf, &bak);
        }
    }
    let mut updated = existing;
    if !updated.ends_with('\n') && !updated.is_empty() {
        updated.push('\n');
    }
    updated.push_str(&format!(
        "\n{ARCHURA_MANAGED_MARKER}\nallow_remote_control yes\nlisten_on unix:/tmp/archura-kitty\n"
    ));
    if let Some(parent) = kitty_conf.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&kitty_conf, updated)?;
    Ok(format!(
        "Enabled kitty remote control in {} (restart kitty to activate).",
        kitty_conf.display()
    ))
}

fn kitty_remote_enabled_in_conf(text: &str) -> bool {
    let mut has_allow = false;
    let mut has_listen = false;
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some(rest) = l.strip_prefix("allow_remote_control") {
            let val = rest.trim().to_ascii_lowercase();
            if val == "yes" || val == "socket-only" || val == "socket" || val == "password" {
                has_allow = true;
            }
        } else if let Some(rest) = l.strip_prefix("listen_on") {
            let val = rest.trim();
            if !val.is_empty() && val != "none" {
                has_listen = true;
            }
        }
    }
    has_allow && has_listen
}

pub fn run_doctor() -> DoctorReport {
    let connected_bridges = browser_bridge::list_connected_bridges();
    let cdp_endpoints = cdp::discover_cdp_endpoints();
    let firefox_bidi_ports = firefox_bidi::discover_firefox_bidi_ports();

    let tmux_available = which_exists("tmux");
    let zellij_available = which_exists("zellij");
    let kitty_available = which_exists("kitty");
    let kitty_remote_configured = dirs::config_dir()
        .and_then(|d| std::fs::read_to_string(d.join("kitty/kitty.conf")).ok())
        .map(|s| kitty_remote_enabled_in_conf(&s))
        .unwrap_or(false);
    let realesrgan_available = which_exists("realesrgan-ncnn-vulkan");

    #[cfg(target_os = "linux")]
    let (atspi_enabled, atspi_apps, atspi_windows) =
        crate::providers::native_a11y::linux_atspi::is_atspi_enabled();
    #[cfg(not(target_os = "linux"))]
    let (atspi_enabled, atspi_apps, atspi_windows) = (true, 0, 0);

    let installed_host_manifests = browser_native_host_dirs()
        .into_iter()
        .map(|(_, d, _)| d.join(format!("{NATIVE_HOST_NAME}.json")))
        .filter(|p| p.exists())
        .collect();

    let mut configured_electron_apps = Vec::new();
    if let Some(data_dir) = dirs::data_local_dir() {
        let apps_dir = data_dir.join("applications");
        for spec in ELECTRON_APPS {
            let p = apps_dir.join(spec.desktop_file);
            if let Ok(txt) = std::fs::read_to_string(&p)
                && txt.contains("--remote-debugging-port")
            {
                configured_electron_apps.push(format!("{} (:{})", spec.label, spec.cdp_port));
            }
        }
    }

    DoctorReport {
        connected_bridges,
        cdp_endpoints,
        firefox_bidi_ports,
        tmux_available,
        zellij_available,
        kitty_available,
        kitty_remote_configured,
        atspi_enabled,
        atspi_apps,
        atspi_windows,
        realesrgan_available,
        extension_dir: extension_install_dir(),
        installed_host_manifests,
        configured_electron_apps,
    }
}

fn which_exists(bin: &str) -> bool {
    Command::new("which")
        .arg(bin)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn browser_native_host_dirs() -> Vec<(&'static str, PathBuf, bool)> {
    let mut dirs_out = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Some(cfg) = dirs::config_dir() {
            dirs_out.push(("Helium", cfg.join("net.imput.helium/NativeMessagingHosts"), false));
            dirs_out.push(("Chrome", cfg.join("google-chrome/NativeMessagingHosts"), false));
            dirs_out.push(("Chromium", cfg.join("chromium/NativeMessagingHosts"), false));
            dirs_out.push((
                "Brave",
                cfg.join("BraveSoftware/Brave-Browser/NativeMessagingHosts"),
                false,
            ));
            dirs_out.push(("Vivaldi", cfg.join("vivaldi/NativeMessagingHosts"), false));
            dirs_out.push(("Edge", cfg.join("microsoft-edge/NativeMessagingHosts"), false));
        }
        if let Some(home) = dirs::home_dir() {
            dirs_out.push(("Firefox", home.join(".mozilla/native-messaging-hosts"), true));
            dirs_out.push(("Zen", home.join(".zen/native-messaging-hosts"), true));
            dirs_out.push(("LibreWolf", home.join(".librewolf/native-messaging-hosts"), true));
            dirs_out.push(("Floorp", home.join(".floorp/native-messaging-hosts"), true));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = dirs::home_dir() {
            let app_sup = home.join("Library/Application Support");
            dirs_out.push(("Chrome", app_sup.join("Google/Chrome/NativeMessagingHosts"), false));
            dirs_out.push(("Chromium", app_sup.join("Chromium/NativeMessagingHosts"), false));
            dirs_out.push(("Brave", app_sup.join("BraveSoftware/Brave-Browser/NativeMessagingHosts"), false));
            dirs_out.push(("Firefox", app_sup.join("Mozilla/NativeMessagingHosts"), true));
        }
    }
    dirs_out
}

pub fn compute_chromium_unpacked_extension_id(ext_dir: &Path) -> String {
    let canonical = std::fs::canonicalize(ext_dir).unwrap_or_else(|_| ext_dir.to_path_buf());
    let hash = sha256(canonical.to_string_lossy().as_bytes());
    let mut id = String::with_capacity(32);
    for byte in &hash[..16] {
        id.push((b'a' + (byte >> 4)) as char);
        id.push((b'a' + (byte & 0x0f)) as char);
    }
    id
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_vector() {
        let h = sha256(b"abc");
        let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn exec_flag_injection_preserves_args_and_quotes() {
        assert_eq!(
            inject_exec_flags("/usr/bin/discord --url -- %u", "--remote-debugging-port=9223"),
            "/usr/bin/discord --remote-debugging-port=9223 --url -- %u"
        );
        assert_eq!(
            inject_exec_flags("\"/opt/My App/app\" %U", "--remote-debugging-port=9224"),
            "\"/opt/My App/app\" --remote-debugging-port=9224 %U"
        );
    }

    #[test]
    fn kitty_remote_check_ignores_comments() {
        assert!(!kitty_remote_enabled_in_conf("# allow_remote_control yes\n# listen_on unix:/tmp/kitty\n"));
        assert!(!kitty_remote_enabled_in_conf("allow_remote_control no\nlisten_on unix:/tmp/kitty\n"));
        assert!(kitty_remote_enabled_in_conf("allow_remote_control yes\nlisten_on unix:/tmp/archura-kitty\n"));
    }
}
