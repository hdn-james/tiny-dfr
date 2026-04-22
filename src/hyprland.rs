use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::os::fd::{AsFd, BorrowedFd};
use std::env;

pub struct HyprlandListener {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    pub active_class: String,
    pub active_title: String,
}

impl HyprlandListener {
    pub fn connect() -> Option<HyprlandListener> {
        let instance_sig = env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
        let runtime_dir = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        let socket_path = format!("{runtime_dir}/hypr/{instance_sig}/.socket2.sock");

        let stream = UnixStream::connect(&socket_path).ok()?;
        stream.set_nonblocking(true).ok()?;
        let reader = BufReader::new(stream.try_clone().ok()?);

        Some(HyprlandListener {
            stream,
            reader,
            active_class: String::new(),
            active_title: String::new(),
        })
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let mut line = String::new();

        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if let Some(rest) = trimmed.strip_prefix("activewindow>>") {
                        let parts: Vec<&str> = rest.splitn(2, ',').collect();
                        let new_class = parts.first().unwrap_or(&"").to_string();
                        let new_title = parts.get(1).unwrap_or(&"").to_string();
                        if new_class != self.active_class {
                            self.active_class = new_class;
                            self.active_title = new_title;
                            changed = true;
                        }
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        changed
    }
}

impl AsFd for HyprlandListener {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}
