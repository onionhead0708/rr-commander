// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A small FTP server on a local directory, a thread per connection.
//! Password `secret`.

use std::{
    fs,
    io::{self, BufRead as _, BufReader, Seek as _, Write as _},
    net::{TcpListener, TcpStream},
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// What the tests can change while it runs.
#[derive(Default)]
pub struct Knobs {
    /// Only `LIST`, as old servers.
    pub no_mlsd: AtomicBool,
    /// With `no_mlsd`: exact times one by one, as vsftpd.
    pub mdtm: AtomicBool,
    /// Data connections open, but nothing comes.
    pub stall_data: AtomicBool,
    /// Connections made.
    pub connections: AtomicUsize,
}

pub fn start(root: &Path) -> (u16, Arc<Knobs>) {
    let knobs = Arc::new(Knobs::default());
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (root, shared) = (root.to_owned(), knobs.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (root, knobs) = (root.clone(), shared.clone());
            knobs.connections.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let _ = serve(stream.unwrap(), &root, &knobs);
            });
        }
    });
    (port, knobs)
}

fn stamp(time: std::time::SystemTime) -> String {
    jiff::Timestamp::try_from(time)
        .unwrap()
        .strftime("%Y%m%d%H%M%S")
        .to_string()
}

fn machine_line(name: &str, m: &fs::Metadata, path: &Path) -> String {
    let kind = if m.is_symlink() {
        format!("OS.unix=slink:{}", fs::read_link(path).unwrap().display())
    } else if m.is_dir() {
        "dir".into()
    } else {
        "file".into()
    };
    format!(
        "type={kind};size={};modify={};UNIX.mode={:04o}; {name}",
        m.len(),
        stamp(m.modified().unwrap()),
        m.mode() & 0o7777
    )
}

fn list_line(name: &str, m: &fs::Metadata, path: &Path) -> String {
    let (kind, tail) = if m.is_symlink() {
        let target = fs::read_link(path).unwrap();
        ('l', format!(" -> {}", target.display()))
    } else if m.is_dir() {
        ('d', String::new())
    } else {
        ('-', String::new())
    };
    format!("{kind}rw-r--r-- 1 0 0 {} Jan 2 2020 {name}{tail}", m.len())
}

fn serve(stream: TcpStream, root: &Path, knobs: &Knobs) -> io::Result<()> {
    let mut out = stream.try_clone()?;
    let mut say = move |text: &str| out.write_all(format!("{text}\r\n").as_bytes());
    say("220 test")?;
    let mut cwd = PathBuf::from("/home");
    let mut rest = 0;
    let mut data: Option<TcpListener> = None;
    let mut rename: Option<PathBuf> = None;
    for line in BufReader::new(stream).lines() {
        let line = line?;
        let (command, arg) = line.split_once(' ').unwrap_or((&line, ""));
        let path = cwd.join(arg);
        let real = root.join(path.strip_prefix("/").unwrap());
        let done = |result: io::Result<()>| match result {
            Ok(()) => "250 done",
            Err(_) => "550 no",
        };
        let mlsd = !knobs.no_mlsd.load(Ordering::SeqCst);
        match command {
            "USER" => say("331 password")?,
            "PASS" if arg == "secret" => say("230 in")?,
            "PASS" => say("530 wrong")?,
            "FEAT" if mlsd => say("211-have\r\n MLST type*;size*;\r\n MFMT\r\n UTF8\r\n211 end")?,
            "FEAT" if knobs.mdtm.load(Ordering::SeqCst) => {
                say("211-have\r\n MDTM\r\n211 end")?;
            }
            "FEAT" => say("500 what")?,
            "MDTM" => match fs::metadata(&real).and_then(|m| m.modified()) {
                Ok(time) => say(&format!("213 {}", stamp(time)))?,
                Err(_) => say("550 no")?,
            },
            "OPTS" | "TYPE" | "NOOP" => say("200 ok")?,
            "PWD" => say(&format!("257 \"{}\"", cwd.display()))?,
            "CWD" if real.is_dir() => {
                cwd = path;
                say("250 there")?;
            }
            "CWD" => say("550 no folder")?,
            "PASV" => {
                let listener = TcpListener::bind(("127.0.0.1", 0))?;
                let port = listener.local_addr()?.port();
                data = Some(listener);
                // A wrong address, as behind a router.
                let (hi, lo) = (port >> 8, port & 255);
                say(&format!("227 passive (10,0,0,1,{hi},{lo})"))?;
            }
            "REST" => {
                rest = arg.parse().unwrap();
                say("350 from there")?;
            }
            "MLSD" | "LIST" | "RETR" | "STOR" | "APPE" => {
                let Some(listener) = data.take() else {
                    say("425 no data connection")?;
                    continue;
                };
                // Refused before the connection is used.
                let file = match command {
                    "RETR" => Some(fs::File::open(&real).and_then(|mut file| {
                        file.seek(io::SeekFrom::Start(std::mem::take(&mut rest)))?;
                        Ok(file)
                    })),
                    "APPE" => Some(fs::OpenOptions::new().append(true).open(&real)),
                    "STOR" => Some(fs::File::create(&real)),
                    _ => None,
                };
                if let Some(Err(_)) = &file {
                    say("550 no such file")?;
                    continue;
                }
                let (mut conn, _) = listener.accept()?;
                say("150 here it comes")?;
                if knobs.stall_data.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_secs(3600));
                }
                match file {
                    Some(Ok(mut file)) if command == "RETR" => {
                        io::copy(&mut file, &mut conn)?;
                    }
                    Some(Ok(mut file)) => {
                        io::copy(&mut conn, &mut file)?;
                    }
                    _ => {
                        let folder = root.join(cwd.strip_prefix("/").unwrap());
                        if command == "MLSD" {
                            conn.write_all(b"type=cdir; .\r\n")?;
                        }
                        for entry in fs::read_dir(folder)? {
                            let entry = entry?;
                            let name = entry.file_name().into_string().unwrap();
                            let m = entry.metadata()?;
                            let line = if command == "MLSD" {
                                machine_line(&name, &m, &entry.path())
                            } else {
                                list_line(&name, &m, &entry.path())
                            };
                            conn.write_all(format!("{line}\r\n").as_bytes())?;
                        }
                    }
                }
                drop(conn);
                say("226 all")?;
            }
            "MLST" if mlsd => match fs::symlink_metadata(&real) {
                Ok(m) => {
                    let line = machine_line(arg, &m, &real);
                    say(&format!("250-info\r\n {line}\r\n250 end"))?;
                }
                Err(_) => say("550 no")?,
            },
            "SITE" => {
                let mut words = arg.splitn(3, ' ');
                assert_eq!(words.next(), Some("CHMOD"));
                let mode = u32::from_str_radix(words.next().unwrap(), 8).unwrap();
                let real = root.join(words.next().unwrap().strip_prefix('/').unwrap());
                let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
                say(match fs::set_permissions(real, mode) {
                    Ok(()) => "200 done",
                    Err(_) => "550 no",
                })?;
            }
            "MFMT" => {
                let (time, name) = arg.split_once(' ').unwrap();
                let time = jiff::civil::DateTime::strptime("%Y%m%d%H%M%S", time).unwrap();
                let time = time.to_zoned(jiff::tz::TimeZone::UTC).unwrap().timestamp();
                let real = root.join(name.strip_prefix('/').unwrap());
                fs::File::open(real)?.set_modified(time.into())?;
                say("213 done")?;
            }
            "MKD" => say(if fs::create_dir(&real).is_ok() {
                "257 \"made\""
            } else {
                "550 no"
            })?,
            "RMD" => say(done(fs::remove_dir(&real)))?,
            "DELE" => say(done(fs::remove_file(&real)))?,
            "RNFR" => {
                rename = Some(real);
                say("350 to?")?;
            }
            "RNTO" => {
                let from = rename.take().unwrap();
                say(done(fs::rename(from, &real)))?;
            }
            "QUIT" => return say("221 bye"),
            _ => say("502 unknown")?,
        }
    }
    Ok(())
}
