use anyhow::{Context, Result, bail};
use archura_capture::{CaptureRequest, capture_document, default_capture_path, doctor, list_windows, setup};
use archura_core::{CaptureMode, Rect, load_archura, save_archura};
use archura_export::{
    ExportFormat, ExportOptions, UpscaleEngine, copy_to_clipboard, export_to_bytes,
    export_to_file, upscale_document_pixels, upscale_rgba,
};
use clap::{Parser, Subcommand, ValueEnum};
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::{ColorType, ImageEncoder};
use std::io::Cursor;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "archura",
    version,
    about = "Archura — DOM capture & export engine"
)]
struct Cli {
    /// Capture rectangular region
    #[arg(short = 'r', long)]
    region: bool,

    /// Explicit screen rectangle `x,y,w,h` for region capture
    #[arg(long)]
    rect: Option<String>,

    /// Capture active window
    #[arg(short = 'a', long)]
    active: bool,

    /// Capture full screen
    #[arg(short = 'f', long)]
    fullscreen: bool,

    /// Capture window matching title or app class
    #[arg(short = 'w', long)]
    window: Option<String>,

    /// Pre-captured PNG pixels (passed by Spectacle fork to avoid duplicate pixel grab)
    #[arg(long)]
    pixels: Option<PathBuf>,

    /// Delay in seconds before capturing
    #[arg(short = 'd', long, default_value_t = 0)]
    delay: u64,

    /// Copy captured screenshot to clipboard
    #[arg(short = 'c', long)]
    copy: bool,

    /// Upscale pixel assets (2 or 4)
    #[arg(long)]
    upscale: Option<u32>,

    /// Print single-line JSON status (used by Spectacle fork)
    #[arg(long)]
    json: bool,

    /// Output path (.html, .svg, .png, .pdf, .md, or .archura)
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Capture a window or region
    Capture {
        #[arg(long, value_enum, default_value_t = CliCaptureMode::Active)]
        mode: CliCaptureMode,

        #[arg(long)]
        window: Option<String>,

        /// Explicit screen rectangle `x,y,w,h`
        #[arg(long)]
        rect: Option<String>,

        /// Pre-captured PNG pixels file
        #[arg(long)]
        pixels: Option<PathBuf>,

        #[arg(short = 'd', long, default_value_t = 0)]
        delay: u64,

        #[arg(short = 'c', long)]
        copy: bool,

        #[arg(long)]
        upscale: Option<u32>,

        #[arg(long)]
        json: bool,

        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
    },

    /// Export an existing `.archura` archive to HTML, SVG, PNG, PDF, or Markdown
    Export {
        input: PathBuf,

        #[arg(long, value_enum)]
        format: CliExportFormat,

        #[arg(long)]
        scale: Option<f32>,

        #[arg(long)]
        upscale: Option<u32>,

        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
    },

    /// Upscale a standalone PNG image (2x or 4x via Real-ESRGAN Vulkan if installed, else Lanczos3+CAS)
    UpscaleImage {
        input: PathBuf,
        output: PathBuf,
        #[arg(long, default_value_t = 2)]
        factor: u32,
    },

    /// Interactive setup wizard configuring all concrete DOM sources (browsers, Electron CDP, kitty, AT-SPI2)
    Setup {
        /// Accept all recommended setup steps without prompting
        #[arg(short = 'y', long)]
        yes: bool,

        /// Revert all config overrides created by `archura setup`
        #[arg(long)]
        revert: bool,
    },

    /// Check status across all 6 DOM extraction tiers
    Doctor,

    /// List open desktop windows from the compositor stacking order
    Windows,

    /// Inspect a `.archura` archive
    Inspect {
        input: PathBuf,
        #[arg(long)]
        tree: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum CliCaptureMode {
    Region,
    Active,
    Window,
    Fullscreen,
}

#[derive(Clone, Copy, ValueEnum)]
enum CliExportFormat {
    Html,
    Svg,
    Png,
    Pdf,
    Md,
}

impl From<CliExportFormat> for ExportFormat {
    fn from(f: CliExportFormat) -> Self {
        match f {
            CliExportFormat::Html => ExportFormat::Html,
            CliExportFormat::Svg => ExportFormat::Svg,
            CliExportFormat::Png => ExportFormat::Png,
            CliExportFormat::Pdf => ExportFormat::Pdf,
            CliExportFormat::Md => ExportFormat::Markdown,
        }
    }
}

fn parse_rect(raw: &str) -> Result<Rect> {
    let nums: Vec<f32> = raw
        .split([',', 'x', ' '])
        .filter(|s| !s.is_empty())
        .map(|s| s.trim().parse::<f32>())
        .collect::<std::result::Result<_, _>>()
        .with_context(|| format!("invalid --rect `{raw}`, expected x,y,w,h"))?;
    if nums.len() != 4 || nums[2] <= 0.5 || nums[3] <= 0.5 {
        bail!("invalid --rect `{raw}`, expected x,y,w,h with positive width and height");
    }
    Ok(Rect::new(nums[0], nums[1], nums[2], nums[3]))
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Some(Commands::Capture {
            mode,
            window,
            rect,
            pixels,
            delay,
            copy,
            upscale,
            json,
            output,
        }) => {
            let cap_mode = match mode {
                CliCaptureMode::Region => CaptureMode::Region,
                CliCaptureMode::Active => CaptureMode::ActiveWindow,
                CliCaptureMode::Window => CaptureMode::WindowPick,
                CliCaptureMode::Fullscreen => CaptureMode::FullScreen,
            };
            run_capture(cap_mode, window, rect, pixels, delay, copy, upscale, json, output)?;
        }

        Some(Commands::Export {
            input,
            format,
            scale,
            upscale,
            output,
        }) => {
            let mut doc = load_archura(&input)?;
            if let Some(factor) = upscale
                && factor >= 2
            {
                let rep = upscale_document_pixels(&mut doc, factor, UpscaleEngine::Auto)?;
                println!(
                    "Upscaled {} asset(s) {}x via {} ({}x{})",
                    rep.assets_upscaled, factor, rep.engine_used, rep.new_width, rep.new_height
                );
            }
            let fmt: ExportFormat = format.into();
            let mut opts = ExportOptions::from_doc(&doc);
            if let Some(s) = scale {
                opts.scale = s;
            }
            let out_path = output.unwrap_or_else(|| input.with_extension(fmt.extension()));
            export_to_file(&doc, fmt, &opts, &out_path)?;
            println!(
                "Exported {} ({}) -> {}",
                fmt.extension().to_uppercase(),
                doc.manifest.dom_source.badge_label(),
                out_path.display()
            );
        }

        Some(Commands::UpscaleImage {
            input,
            output,
            factor,
        }) => {
            let img = image::open(&input)
                .with_context(|| format!("failed to open {}", input.display()))?
                .to_rgba8();
            let (upscaled, engine) = upscale_rgba(&img, factor, UpscaleEngine::Auto)?;
            let mut encoded = Cursor::new(Vec::new());
            let enc = PngEncoder::new_with_quality(
                &mut encoded,
                CompressionType::Fast,
                PngFilterType::Sub,
            );
            enc.write_image(
                upscaled.as_raw(),
                upscaled.width(),
                upscaled.height(),
                ColorType::Rgba8.into(),
            )?;
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&output, encoded.into_inner())?;
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "engine": engine,
                    "width": upscaled.width(),
                    "height": upscaled.height(),
                })
            );
        }

        Some(Commands::Setup { yes, revert }) => {
            if revert {
                for line in setup::revert_setup()? {
                    println!("  {line}");
                }
            } else {
                setup::run_interactive_setup(yes)?;
            }
        }

        Some(Commands::Doctor) => {
            let d = doctor();
            println!("Archura Doctor");
            println!(
                "  Browser Bridge: {} live connection(s) ({} host manifest(s) installed)",
                d.connected_bridges.len(),
                d.installed_host_manifests.len()
            );
            for b in &d.connected_bridges {
                println!("    - {} (pid {}, sock {})", b.browser, b.pid, b.socket_path);
            }
            println!(
                "  CDP Endpoints:  {} live | {} Electron override(s) configured",
                d.cdp_endpoints.len(),
                d.configured_electron_apps.len()
            );
            for ep in &d.cdp_endpoints {
                println!("    - live 127.0.0.1:{} ({})", ep.port, ep.source);
            }
            for app in &d.configured_electron_apps {
                println!("    - configured {app}");
            }
            println!("  Firefox BiDi:   {} live", d.firefox_bidi_ports.len());
            println!(
                "  Terminals:      tmux={} zellij={} kitty={} (remote={})",
                if d.tmux_available { "yes" } else { "no" },
                if d.zellij_available { "yes" } else { "no" },
                if d.kitty_available { "yes" } else { "no" },
                if d.kitty_remote_configured { "enabled" } else { "off" },
            );
            println!(
                "  AT-SPI2:        {} ({} apps, {} windows)",
                if d.atspi_enabled { "ENABLED" } else { "DISABLED" },
                d.atspi_apps,
                d.atspi_windows
            );
            println!(
                "  Upscaler:       {}",
                if d.realesrgan_available {
                    "realesrgan-ncnn-vulkan (GPU) + Lanczos3+CAS"
                } else {
                    "Lanczos3+CAS (built-in)"
                }
            );
        }

        Some(Commands::Windows) => {
            let wins = list_windows();
            for (i, w) in wins.iter().rev().enumerate() {
                let act = if w.active { " [ACTIVE]" } else { "" };
                let pid = w.pid.map(|p| format!(" pid={p}")).unwrap_or_default();
                let r = w.effective_rect();
                println!(
                    "[{i}] {}{}{} — \"{}\" ({:.0}x{:.0} @ {:.0},{:.0})",
                    w.app_class, act, pid, w.title, r.width, r.height, r.x, r.y
                );
            }
        }

        Some(Commands::Inspect { input, tree }) => {
            let doc = load_archura(&input)?;
            let stats = doc.stats();
            println!("Archive:  {}", input.display());
            println!("  Source: {}", doc.manifest.dom_source.badge_label());
            println!("  App:    {} — \"{}\"", doc.manifest.app_name, doc.manifest.window_title);
            println!(
                "  Size:   {:.0}x{:.0} @ {:.1}x",
                doc.manifest.original_width, doc.manifest.original_height, doc.manifest.scale_factor
            );
            println!(
                "  Nodes:  {} total ({} semantic, {} images, {} inline SVGs)",
                stats.total_nodes, stats.semantic_nodes, stats.hybrid_image_nodes, stats.svg_nodes
            );
            if tree {
                print_tree(&doc.root, 0);
            }
        }

        None => {
            let mode = if cli.region || cli.rect.is_some() {
                CaptureMode::Region
            } else if cli.fullscreen {
                CaptureMode::FullScreen
            } else if cli.window.is_some() {
                CaptureMode::WindowPick
            } else {
                CaptureMode::ActiveWindow
            };
            run_capture(
                mode,
                cli.window,
                cli.rect,
                cli.pixels,
                cli.delay,
                cli.copy,
                cli.upscale,
                cli.json,
                cli.output,
            )?;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_capture(
    mode: CaptureMode,
    window: Option<String>,
    rect: Option<String>,
    pixels_path: Option<PathBuf>,
    delay: u64,
    copy: bool,
    upscale: Option<u32>,
    json_out: bool,
    output: Option<PathBuf>,
) -> Result<()> {
    if delay > 0 {
        std::thread::sleep(std::time::Duration::from_secs(delay));
    }

    let parsed_rect = match rect {
        Some(ref r) => Some(parse_rect(r)?),
        None => None,
    };

    let pre_pixels = match pixels_path {
        Some(ref p) => Some(
            image::open(p)
                .with_context(|| format!("failed to read --pixels {}", p.display()))?
                .to_rgba8(),
        ),
        None => None,
    };

    let req = CaptureRequest {
        mode,
        window_query: window,
        region: parsed_rect,
        pre_captured_pixels: pre_pixels,
        ..Default::default()
    };

    let mut doc = capture_document(&req)?;
    if let Some(factor) = upscale
        && factor >= 2
        && doc.has_pixel_assets()
    {
        let _ = upscale_document_pixels(&mut doc, factor, UpscaleEngine::Auto)?;
    }

    let stats = doc.stats();
    let has_dom = doc.has_dom();
    let badge = doc.manifest.dom_source.badge_label();

    let saved_path = if let Some(ref out_path) = output {
        if let Some(fmt) = ExportFormat::from_path(out_path) {
            let opts = ExportOptions::from_doc(&doc);
            export_to_file(&doc, fmt, &opts, out_path)?;
        } else {
            save_archura(&doc, out_path)?;
        }
        Some(out_path.clone())
    } else if !copy {
        let p = default_capture_path();
        save_archura(&doc, &p)?;
        Some(p)
    } else {
        None
    };

    if copy {
        let fmt = output
            .as_deref()
            .and_then(ExportFormat::from_path)
            .unwrap_or(ExportFormat::Png);
        let opts = ExportOptions::from_doc(&doc);
        let bytes = export_to_bytes(&doc, fmt, &opts)?;
        copy_to_clipboard(fmt.mime(), &bytes)?;
    }

    if json_out {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "has_dom": has_dom,
                "source": badge,
                "nodes": stats.total_nodes,
                "has_html": doc.dom_html.is_some(),
                "width": doc.manifest.original_width,
                "height": doc.manifest.original_height,
                "path": saved_path.as_ref().map(|p| p.to_string_lossy().to_string()),
            })
        );
    } else if let Some(p) = saved_path {
        println!(
            "Saved ({badge}, {:.0}x{:.0}, {} nodes) -> {}",
            doc.manifest.original_width,
            doc.manifest.original_height,
            stats.total_nodes,
            p.display()
        );
    }

    Ok(())
}

fn print_tree(node: &archura_core::UiNode, depth: usize) {
    let indent = "  ".repeat(depth);
    let label = node
        .display_text()
        .map(|s| format!(" \"{}\"", s.chars().take(60).collect::<String>()))
        .unwrap_or_default();
    println!(
        "{indent}- {} ({:?} {:.0}x{:.0}){label}",
        node.id, node.role, node.bounds.width, node.bounds.height
    );
    for c in &node.children {
        print_tree(c, depth + 1);
    }
}
