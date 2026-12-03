//! RawGraph desktop application (wave 1: interactive loop on built-in test images).
#![cfg_attr(windows, windows_subsystem = "windows")]

mod angle_dial;
mod app;
mod autosave;
mod brush_logic;
mod capture_refresh;
mod cli;
mod clock;
mod collection;
mod compare;
mod color_picker;
#[cfg(test)]
mod split_handles_tests;
mod crop_logic;
mod curve_editor;
mod curve_logic;
mod datadir;
mod develop;
mod dialogs;
mod export;
mod filmstrip;
mod first_frame;
mod live_save;
mod live_thumbs;
mod fine_slider;
mod filter;
mod frames;
mod gpu_path;
mod gpu_real;
mod gpu_session;
mod graph_clip;
mod graph_editor;
mod groups;
mod histogram;
mod history;
mod inspector;
mod dropdown;
mod keyword_panel;
mod gradient_editor;
mod handles;
mod handles_logic;
mod icons;
mod missing_check;
mod metadata_panel;
mod node_ui;
mod prefetch;
mod quick_preview;
mod provider;
mod ranges_logic;
mod macros;
mod recipes;
mod recovery_guard;
mod relink;
mod rename_ops;
mod rename_ui;
mod render;
mod revisions;
mod scan;
mod selection;
mod session;
mod shot;
mod status;
mod splash;
mod testimages;
mod textfit;
mod thumbs;
mod tool_panels;
mod tools;
mod viewer;
#[cfg(test)]
mod gpu_chain_tests;
#[cfg(test)]
mod wave8_tests;
#[cfg(test)]
mod wave8b_tests;
mod windows;
mod workspace;
mod xmp_import;

use std::sync::atomic::Ordering;

/// The version as people read it: `YYMM.N` (see README, Versioning). Cargo holds it as `YY.M.N`.
fn display_version() -> String {
    let part = |s: &str| -> u32 { s.parse().expect("numeric Cargo version part") };
    format_version(part(env!("CARGO_PKG_VERSION_MAJOR")), part(env!("CARGO_PKG_VERSION_MINOR")), part(env!("CARGO_PKG_VERSION_PATCH")))
}

fn format_version(year: u32, month: u32, release: u32) -> String {
    format!("{year:02}{month:02}.{release}")
}

#[cfg(test)]
mod version_tests {
    #[test]
    fn versions_read_yymm_dot_release_without_padding() {
        assert_eq!(super::format_version(26, 11, 3), "2611.3");
        assert_eq!(super::format_version(27, 1, 12), "2701.12");
    }
}

fn main() {
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_some() {
        // Do not create a console for Explorer launches. Attach before first output.
        unsafe { windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS); }
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!("RawGraph {}", display_version());
        return;
    }
    let mut cli = match cli::parse_args(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rawgraph-app: {e}\n\n{}", cli::USAGE);
            std::process::exit(2);
        }
    };
    if cli.help {
        println!("{}", cli::USAGE);
        return;
    }

    if let Some(folder) = &cli.bench_first_frame {
        if let Err(e) = first_frame::validate(folder, cli.data_dir.as_deref(), cli.bench_out.as_deref()) {
            eprintln!("rawgraph-app: {e}");
            std::process::exit(2);
        }
    }
    // The first-frame benchmark empties and refills RawGraph's caches: never in the user's own
    // data folder. Without --data-dir it gets a fresh temporary one (removed again at the end).
    let bench_temp_dir = (cli.bench_first_frame.is_some() && cli.data_dir.is_none()).then(|| std::env::temp_dir().join(format!("rawgraph-bench-{}", std::process::id())));
    if bench_temp_dir.is_some() {
        cli.data_dir.clone_from(&bench_temp_dir);
    }
    let _splash = splash::start(&cli);
    let (w, h) = cli.size.unwrap_or((1600.0, 1000.0));
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("RawGraph")
        .with_inner_size([w, h])
        .with_min_inner_size([900.0, 600.0]);
    if cli.screenshot.is_some() {
        // Reproducible screenshots: fixed size, not restored from a previous run.
        viewport = viewport.with_resizable(true);
    }
    // Same device as egui would create, with the limits the GPU preview needs (never above
    // what the adapter offers, so the request cannot fail on them).
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(create) = &mut wgpu_options.wgpu_setup {
        create.device_descriptor = std::sync::Arc::new(gpu_real::device_descriptor);
    }
    let options = eframe::NativeOptions {
        viewport,
        wgpu_options,
        persist_window: cli.screenshot.is_none() && cli.run_export_node.is_none(),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    let cli_for_app = cli.clone();
    let result = eframe::run_native("RawGraph", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, cli_for_app)))));
    // No orphan Depth Map worker process after the window is gone.
    rawgraph_engine::depth::shutdown_depth_workers();
    if let Err(e) = result {
        eprintln!("rawgraph-app: {e}");
        if let Some(dir) = &bench_temp_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        std::process::exit(1);
    }
    if let Some(dir) = &bench_temp_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    let code = app::EXIT_CODE.load(Ordering::SeqCst);
    if code != 0 {
        std::process::exit(code);
    }
}


mod xmp_export;
