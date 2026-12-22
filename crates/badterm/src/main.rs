// BadTerm - a cross-platform ANSI-BBS telnet client.
// Copyright (C) 2026 Bad Cluster
//
// This program is free software: you can redistribute it and/or modify it
// under the terms of the GNU General Public License as published by the Free
// Software Foundation, either version 3 of the License, or (at your option)
// any later version. See the LICENSE file for details.

// A GUI program on Windows, so no console window opens alongside it; see
// the console module for how command-line use still gets output.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod bezel;
mod clipboard;
mod console;
mod crt;
mod hotkeys;
mod input;
mod keycodes;
mod links;
mod logfile;
#[cfg(target_os = "macos")]
mod macos_app;
#[cfg(target_os = "macos")]
mod macos_urls;
mod macros;
mod png;
#[cfg(test)]
mod reference;
mod render;
mod secrets;
mod selection;
mod settings;
mod sound;
mod stats;
mod trace;
mod ui;
mod updater;
mod viewer;

use std::path::PathBuf;
use std::process::ExitCode;

use badterm_core::dialer::Entry;
use winit::event_loop::EventLoop;

const USAGE: &str = "\
Usage: badterm [OPTIONS] [ADDRESS [PORT] | FILE]

Connect to ADDRESS (host, host:port, telnet://host:port, raw://host:port or
ssh://user@host:port), or to a host and a port given as two words. With no
address, BadTerm starts unconnected; Alt-D
(Cmd-D on macOS) opens the dialing directory. A FILE (ANSI art) opens in
the viewer.

Options:
  --import FILE   Add the entries in FILE to the dialing directory and exit
                  (SyncTERM .lst, NetRunner .phn, icy_term's phonebook.toml,
                  Qodem fonebook.txt, magiterm.ini, EtherTerm .xml, .csv such as
                  the Telnet BBS Guide's, .json or .toml). What a list says about
                  files, folders, scripts, keys and macros is left out, unless:
    --mine          the list is your own (a backup, say): keep all of it
  --export FILE   Write the dialing directory to FILE and exit; the format
                  follows the extension (.toml keeps everything; .lst, .csv,
                  .json). Without the passwords, unless:
    --with-passwords  put them in, from the keychain too
  --paths         Print where the directory, captures, downloads and the log
                  are stored and exit
  --config DIR    Keep the directory, settings and the rest in DIR (a file
                  named 'portable' beside the program keeps them in a 'data'
                  folder beside it)
  --x11           On Linux, open the window through X11 even on a Wayland
                  desktop, where files cannot be dropped on it otherwise
  --render IN OUT Draw the ANSI file IN to the PNG image OUT and exit. With:
    --screen        only the final 80x25 screen (for a captured session),
                    not the whole file
    --crt MODE      phosphor mode: color, green or amber
    --scanlines S   their strength: off, light, medium or strong
    --glow G        how much bright text glows: off, light, medium or strong
    --curvature C   the glass: off, slight, medium or strong
    --nine-dot      9-dot characters
    --aspect        4:3, as on a CRT
    --font NAME     topaz, topaz-plus, microknight, microknight-plus,
                    p0t-noodle or mosoul (Amiga art), or a code page:
                    cp866, koi8-r, cp1251, iso-8859-2, cp850, ...
    --bezel NAME    draw a monitor bezel around it (as in the settings,
                    e.g. 'Beige, 1980s', or one of your own)
  -h, --help      Show this help
  -V, --version   Show the version";

/// A folder given with `--config`, for everything BadTerm keeps.
static CONFIG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn paths() -> app::Paths {
    app::Paths::new(CONFIG.get().cloned())
}

enum Command {
    /// Start, calling an address or showing a file.
    Run(Option<Box<Entry>>, Option<PathBuf>),
    /// The same, with an X11 window.
    RunX11(Option<Box<Entry>>, Option<PathBuf>),
    /// The file, and whether the list is the user's own.
    Import(PathBuf, bool),
    /// The file, and whether with the passwords.
    Export(PathBuf, bool),
    Paths,
    Render(PathBuf, PathBuf, viewer::RenderOptions),
}

fn parse_args() -> Result<Command, String> {
    parse(std::env::args().skip(1))
}

/// A `file:` address, as a desktop may hand over a file to open: the path.
fn file_url(arg: &str) -> Option<PathBuf> {
    let rest = arg.strip_prefix("file://")?;
    // (file:///x and file://localhost/x are both this computer's.)
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    // (On Windows, file:///C:/x is C:/x.)
    let path = if cfg!(windows) && path.as_bytes().get(2) == Some(&b':') { &path[1..] } else { path };
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    let path = PathBuf::from(String::from_utf8(out).ok()?);
    path.is_absolute().then_some(path)
}

/// The file or folder an option takes: the next word, which is not another
/// option (`--export --with-passwords` has forgotten its file).
fn path_after(args: &mut impl Iterator<Item = String>, option: &str, what: &str) -> Result<PathBuf, String> {
    match args.next() {
        Some(a) if !a.starts_with("--") => Ok(a.into()),
        _ => Err(format!("{option} needs a {what}")),
    }
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut cmd = Command::Run(None, None);
    let mut x11 = false;
    // The --render options may come before or after it, and between its
    // input and output: those are the two words after it that are not
    // options.
    let mut render = viewer::RenderOptions::default();
    let mut render_files: Option<(Option<PathBuf>, Option<PathBuf>)> = None;
    // (Either before or after the file.)
    let (mut mine, mut passwords) = (false, false);
    // A port has been given as a word of its own.
    let mut port_given = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("badterm {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--import" => cmd = Command::Import(path_after(&mut args, "--import", "file")?, mine),
            "--export" => cmd = Command::Export(path_after(&mut args, "--export", "file")?, passwords),
            "--mine" => {
                mine = true;
                if let Command::Import(_, own) = &mut cmd {
                    *own = true;
                }
            }
            "--with-passwords" => {
                passwords = true;
                if let Command::Export(_, with) = &mut cmd {
                    *with = true;
                }
            }
            "--paths" => cmd = Command::Paths,
            "--config" => {
                let dir = path_after(&mut args, "--config", "folder")?;
                let dir = std::path::absolute(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                CONFIG.set(dir).map_err(|_| "--config once only")?;
            }
            "--x11" => x11 = true,
            "--render" => render_files = Some((None, None)),
            "--screen" => render.screen_only = true,
            "--nine-dot" => render.nine_dot = true,
            "--aspect" => render.aspect = true,
            "--bezel" => {
                let name = args.next().ok_or("--bezel needs a bezel name")?;
                let dir = paths().bezels;
                let bezel = bezel::Bezel::find(&name, &dir)
                    .map_err(|e| format!("{e:#} (bezels: {})", bezel::names(&dir).join(", ")))?;
                render.bezel = Some(bezel);
            }
            "--font" => {
                let name = args.next().ok_or("--font needs a font name")?;
                let slug = |n: &str| n.to_ascii_lowercase().replace(' ', "-").replace('\'', "");
                render.font = render::EXTRA_FONTS
                    .iter()
                    .find(|(_, n)| slug(n) == slug(&name))
                    .map(|&(id, _)| id)
                    .or_else(|| {
                        render::CODEPAGE_FONTS.iter().find(|(_, n, _)| slug(n) == slug(&name)).map(|&(id, ..)| id)
                    })
                    .ok_or_else(|| format!("unknown font {name}"))?;
            }
            "--glow" => {
                let want = args.next().unwrap_or_default().to_ascii_lowercase();
                render.glow = crt::Glow::ALL
                    .into_iter()
                    .find(|g| g.name().to_ascii_lowercase() == want)
                    .ok_or("--glow needs off, light, medium or strong")?;
            }
            "--curvature" => {
                let want = args.next().unwrap_or_default().to_ascii_lowercase();
                render.curvature = crt::Curvature::ALL
                    .into_iter()
                    .find(|c| c.name().to_ascii_lowercase().starts_with(&want) && !want.is_empty())
                    .ok_or("--curvature needs off, slight, medium or strong")?;
            }
            "--scanlines" => {
                let want = args.next().unwrap_or_default().to_ascii_lowercase();
                render.scanlines = crt::Scanlines::ALL
                    .into_iter()
                    .find(|s| s.name().eq_ignore_ascii_case(&want))
                    .ok_or("--scanlines needs off, light, medium or strong")?;
            }
            "--crt" => {
                render.crt = match args.next().as_deref() {
                    Some("off") => crt::CrtMode::Off,
                    Some("color") => crt::CrtMode::Color,
                    Some("green") => crt::CrtMode::Green,
                    Some("amber") => crt::CrtMode::Amber,
                    _ => return Err("--crt needs off, color, green or amber".into()),
                }
            }
            a if a.starts_with('-') => return Err(format!("unknown option {a}")),
            // --render's input, then its output.
            a if matches!(render_files, Some((None, _) | (_, None))) => {
                if let Some((input, output)) = &mut render_files {
                    let slot = if input.is_none() { input } else { output };
                    *slot = Some(a.into());
                }
            }
            // A port after a host, as telnet and PuTTY take it: one, and
            // not after an address that has one.
            a if matches!(cmd, Command::Run(Some(_), None)) => match (&mut cmd, a.parse::<u16>()) {
                (Command::Run(Some(entry), _), Ok(port @ 1..))
                    if !port_given && entry.port == entry.protocol.default_port() =>
                {
                    entry.port = port;
                    port_given = true;
                }
                _ => return Err(format!("one address at a time (and then a port): {a}")),
            },
            // An art file to view, or an address to call.
            a if std::path::Path::new(a).is_file() => cmd = Command::Run(None, Some(PathBuf::from(a))),
            a if a.starts_with("file:") => match file_url(a).filter(|p| p.is_file()) {
                Some(path) => cmd = Command::Run(None, Some(path)),
                None => return Err(format!("no such file: {a}")),
            },
            a => {
                let entry = Entry::from_address(a).ok_or_else(|| format!("not a valid address: {a}"))?;
                cmd = Command::Run(Some(Box::new(entry)), None);
            }
        }
    }
    Ok(match (render_files, cmd) {
        (Some((Some(input), Some(output))), _) => Command::Render(input, output, render),
        (Some((None, _)), _) => return Err("--render needs an input and an output file".into()),
        (Some((_, None)), _) => return Err("--render needs an output file".into()),
        (None, Command::Run(entry, file)) if x11 => Command::RunX11(entry, file),
        (None, cmd) => cmd,
    })
}

fn main() -> ExitCode {
    let has_console = console::attach();
    let stderr = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).build();
    let cmd = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            console::report_error(&format!("{e}\n\n{USAGE}"), has_console);
            return ExitCode::from(2);
        }
    };
    let paths = paths();
    // The window keeps a log a user can find, and says where it is if it
    // crashes; the command line writes to the terminal it was run in.
    if let Command::Run(..) | Command::RunX11(..) = cmd {
        logfile::Logger::new(&paths.logs, stderr).install();
        logfile::on_panic(paths.logs.clone(), has_console);
        log::info!("BadTerm {} on {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH);
    } else {
        let level = stderr.filter();
        if log::set_boxed_logger(Box::new(stderr)).is_ok() {
            log::set_max_level(level);
        }
    }
    let result = match cmd {
        Command::Paths => {
            println!("Dialing directory: {}", paths.directory.display());
            println!("Settings:          {}", paths.settings.display());
            println!("Captures:          {}", paths.captures.display());
            println!("Downloads:         {}", paths.downloads.display());
            println!("Color themes:      {}", paths.themes.display());
            println!("Monitor bezels:    {}", paths.bezels.display());
            println!("SSH known hosts:   {}", paths.known_hosts.display());
            println!("BBS file cache:    {}", paths.bbs_cache.display());
            println!("Scripts:           {}", paths.scripts.display());
            println!("Fonts:             {}", paths.fonts.display());
            println!("Log:               {}", logfile::file_in(&paths.logs).display());
            Ok(())
        }
        Command::Import(file, own) => app::import_into_directory(&paths, &file, own).map(|msg| println!("{msg}")),
        Command::Export(file, passwords) => {
            app::export_directory(&paths, &file, passwords).map(|msg| println!("{msg}"))
        }
        Command::Render(input, output, opts) => {
            viewer::render_file(&input, &output, opts).map(|(w, h)| println!("Wrote {} ({w}x{h})", output.display()))
        }
        Command::Run(startup, view) => run(paths, startup.map(|e| *e), view, false),
        Command::RunX11(startup, view) => run(paths, startup.map(|e| *e), view, true),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            console::report_error(&format!("{e:#}"), has_console);
            ExitCode::FAILURE
        }
    }
}

fn run(paths: app::Paths, startup: Option<Entry>, view: Option<PathBuf>, x11: bool) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    macos_app::keys_repeat_when_held();
    #[cfg(target_os = "macos")]
    if stats::on() {
        macos_app::awake_while_measured();
    }
    let mut builder = EventLoop::<app::UserEvent>::with_user_event();
    #[cfg(all(unix, not(target_os = "macos")))]
    if x11 {
        winit::platform::x11::EventLoopBuilderExtX11::with_x11(&mut builder);
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = x11;
    let event_loop = builder.build()?;
    #[cfg(target_os = "macos")]
    {
        let proxy = event_loop.create_proxy();
        macos_urls::install(move |url| {
            // Fails only once the event loop has exited.
            let _ = proxy.send_event(app::UserEvent::OpenUrl(url));
        });
    }
    let mut app = app::App::new(app::Proxy::Loop(event_loop.create_proxy()), paths, startup, view);
    event_loop.run_app(&mut app)?;
    // (A window that could not be opened ends the loop at once.)
    app.failure().map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(|a| a.to_string()))
    }

    /// A host and a port as two words, as telnet and PuTTY take them.
    #[test]
    fn a_host_and_a_port() {
        let Ok(Command::Run(Some(e), None)) = parsed(&["bbs.example.org", "2323"]) else { panic!() };
        assert_eq!((e.host.as_str(), e.port), ("bbs.example.org", 2323));
        assert!(parsed(&["bbs.example.org", "0"]).is_err());
        assert!(parsed(&["bbs.example.org", "other.example.org"]).is_err());
        // One port, and none after an address that has one.
        assert!(parsed(&["bbs.example.org", "2", "3"]).is_err());
        assert!(parsed(&["telnet://bbs.example.org:2323", "23"]).is_err());
        assert!(parsed(&["bbs.example.org:2323", "2324"]).is_err());
        let Ok(Command::Run(Some(e), None)) = parsed(&["ssh://bbs.example.org", "2222"]) else { panic!() };
        assert_eq!(e.port, 2222);
        assert!(matches!(parsed(&["--x11", "bbs.example.org"]), Ok(Command::RunX11(Some(_), None))));
    }

    /// `--render IN OUT` with its options anywhere, before, after or
    /// between the two; an option is never taken for a file.
    #[test]
    fn render_takes_two_files_and_its_options_anywhere() {
        let render = |args: &[&str]| match parsed(args) {
            Ok(Command::Render(i, o, opts)) => Ok((i, o, opts.nine_dot, opts.screen_only)),
            Ok(_) => Err("not a render".to_string()),
            Err(e) => Err(e),
        };
        let want = Ok((PathBuf::from("in.ans"), PathBuf::from("out.png"), true, false));
        assert_eq!(render(&["--render", "in.ans", "out.png", "--nine-dot"]), want);
        assert_eq!(render(&["--nine-dot", "--render", "in.ans", "out.png"]), want);
        assert_eq!(render(&["--render", "in.ans", "--nine-dot", "out.png"]), want);
        assert_eq!(render(&["--render", "--nine-dot", "in.ans", "out.png"]), want);
        // An option is not an output file: it says what is missing.
        let e = render(&["--render", "in.ans", "--nine-dot"]).unwrap_err();
        assert!(e.contains("needs an output file"), "{e}");
        let e = render(&["--render", "--screen"]).unwrap_err();
        assert!(e.contains("needs an input and an output file"), "{e}");
        // Nor a file to import, export or keep settings in.
        assert!(matches!(parsed(&["--export", "--with-passwords"]), Err(e) if e.contains("needs a file")));
        assert!(matches!(parsed(&["--import", "--mine"]), Err(e) if e.contains("needs a file")));
        let Ok(Command::Export(file, true)) = parsed(&["--export", "list.toml", "--with-passwords"]) else { panic!() };
        assert_eq!(file, PathBuf::from("list.toml"));
    }

    /// A file a desktop hands over as an address.
    #[test]
    fn a_file_by_its_address() {
        let dir = std::env::temp_dir().join(format!("badterm args {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.ans");
        std::fs::write(&file, "x").unwrap();
        let url = format!("file://{}", file.display().to_string().replace(' ', "%20"));
        let Ok(Command::Run(None, Some(path))) = parsed(&[&url]) else { panic!("{url}") };
        assert_eq!(path, file);
        if cfg!(windows) {
            assert_eq!(file_url("file://localhost/C:/x%41"), Some(PathBuf::from("C:/xA")));
            assert_eq!(file_url("file://localhost/tmp/x%41"), None, "a path without its drive");
        } else {
            assert_eq!(file_url("file://localhost/tmp/x%41"), Some(PathBuf::from("/tmp/xA")));
        }
        assert!(parsed(&["file:///no/such/file.ans"]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
