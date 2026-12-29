use localhub_agent::transport::{Enrollment, tls};
use localhub_core::{
    Error,
    clipboard::{MAX_TEXT, Peer},
    clipboard_client::{Client, Failure},
    private_dir,
};
use std::{
    env,
    io::{Read, stdin},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};
use uuid::Uuid;

enum Action {
    List,
    Inbox { notify: bool },
    Send { to: Peer, stdin: bool },
    Receive(Uuid),
    Dismiss(Uuid),
}
impl Action {
    fn parse(args: &[String]) -> Result<Self, Error> {
        Ok(match args {
            [cmd] if cmd == "list" => Self::List,
            [cmd] if cmd == "inbox" => Self::Inbox { notify: false },
            [cmd, flag] if cmd == "inbox" && flag == "--notify" => Self::Inbox { notify: true },
            [cmd, kind, id, rest @ ..] if cmd == "send"
                && (rest.is_empty() || rest == ["--stdin"]) => Self::Send {
                    to: Peer { kind: kind.parse()?, id: id.parse()? }, stdin: !rest.is_empty(),
                },
            [cmd, id] if cmd == "receive" => Self::Receive(id.parse()?),
            [cmd, id] if cmd == "dismiss" => Self::Dismiss(id.parse()?),
            _ => return Err("usage: localhub clipboard list|inbox [--notify]|send KIND UUID [--stdin]|receive MESSAGE_UUID|dismiss MESSAGE_UUID".into()),
        })
    }
}

fn utility(name: &str) -> Result<PathBuf, Error> {
    env::var_os("PATH")
        .into_iter()
        .flat_map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .map(|path| path.join(name))
        .find(|path| {
            path.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .ok_or_else(|| format!("{name} is unavailable on PATH").into())
}

fn wayland(name: &str) -> Result<PathBuf, Error> {
    if !["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
        .into_iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return Err(
            "No Wayland session detected. Run this command from a Wayland desktop terminal".into(),
        );
    }
    utility(name).map_err(|_| {
        format!("{name} is unavailable. Install wl-clipboard to use the Wayland clipboard").into()
    })
}

async fn read_wayland(tool: PathBuf) -> Result<Vec<u8>, Error> {
    let mut child = Command::new(tool)
        .args(["--type", "text", "--no-newline"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut output = child.stdout.take().ok_or("wl-paste pipe unavailable")?;
    timeout(Duration::from_secs(3), async {
        let mut bytes = Vec::new();
        (&mut output)
            .take(MAX_TEXT as u64 + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() > MAX_TEXT {
            return Err(Failure::TextSize.into());
        }
        if !child.wait().await?.success() {
            return Err("wl-paste could not read text from this Wayland session".into());
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| "wl-paste timed out in this Wayland session")?
}

fn clipboard_tmpfs() -> Result<PathBuf, Error> {
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from("/dev/shm")])
        .find(|path| {
            path.is_absolute()
                && rustix::fs::statfs(path).is_ok_and(|fs| fs.f_type as u64 == TMPFS_MAGIC)
        })
        .ok_or_else(|| {
            "wl-copy needs a tmpfs runtime directory to avoid staging text on disk".into()
        })
}

async fn copy_wayland(tool: PathBuf, tmpfs: PathBuf, text: &str) -> Result<(), Error> {
    let help = timeout(
        Duration::from_secs(1),
        Command::new(&tool)
            .arg("--help")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    let sensitive = matches!(help, Ok(Ok(output)) if String::from_utf8_lossy(&output.stdout).contains("--sensitive"));
    let mut command = Command::new(tool);
    command
        .env("TMPDIR", tmpfs)
        .args(["--type", "text/plain;charset=utf-8"]);
    if sensitive {
        command.arg("--sensitive");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut pipe = child.stdin.take().ok_or("wl-copy pipe unavailable")?;
    timeout(Duration::from_secs(3), async {
        pipe.write_all(text.as_bytes()).await?;
        drop(pipe);
        if !child.wait().await?.success() {
            return Err("wl-copy could not set text in this Wayland session".into());
        }
        Ok(())
    })
    .await
    .map_err(|_| "wl-copy timed out in this Wayland session")?
}

pub async fn run(id: Uuid, args: &[String]) -> Result<(), Error> {
    let action = Action::parse(args)?;
    let path = private_dir("agent")?.join("enrollment.json");
    if !path.try_exists()? {
        return Err("Pair this agent with a LAN HTTPS hub before using clipboard transfer".into());
    }
    let enrolled = Enrollment::load(&path, id)?;
    let transport = tls(&enrolled.origin, &enrolled.ca)?;
    let client = Client {
        client: &transport,
        origin: &enrolled.origin,
        token: &enrolled.token,
        agent: Some(id),
    };
    match action {
        Action::List => {
            let state = client.state().await?;
            if !state.enabled {
                return Err(Failure::Disabled.into());
            }
            for item in state.recipients {
                println!(
                    "{}  {}  {}",
                    item.peer.kind.as_str(),
                    item.peer.id,
                    item.label
                );
            }
        }
        Action::Inbox { notify } => {
            let state = client.state().await?;
            if !state.enabled {
                return Err(Failure::Disabled.into());
            }
            if state.incoming.is_empty() {
                println!("No pending transfers");
            } else if notify {
                let status = timeout(
                    Duration::from_secs(3),
                    Command::new(utility("notify-send")?)
                        .args([
                            "--app-name=LocalHub",
                            "Clipboard transfer waiting",
                            "Open the LocalHub inbox to receive or dismiss it.",
                        ])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .kill_on_drop(true)
                        .status(),
                )
                .await??;
                if !status.success() {
                    return Err("Desktop notification failed".into());
                }
            }
            for item in state.incoming {
                println!(
                    "{}  {}  {} bytes  {}s left",
                    item.id,
                    item.sender.label,
                    item.bytes,
                    item.remaining_ms.div_ceil(1000)
                );
            }
        }
        Action::Send { to, stdin: input } => {
            let state = client.state().await?;
            let window = state.window_for(to)?;
            let bytes = if input {
                let mut bytes = Vec::new();
                stdin().take(MAX_TEXT as u64 + 1).read_to_end(&mut bytes)?;
                bytes
            } else {
                read_wayland(wayland("wl-paste")?).await?
            };
            let text = String::from_utf8(bytes).map_err(|_| Failure::TextSize)?;
            let sent = client.send(to, window, text).await?;
            println!("{sent}");
        }
        Action::Receive(id) => {
            let tool = wayland("wl-copy")?;
            let tmpfs = clipboard_tmpfs()?;
            let text = client.accept(id).await?;
            copy_wayland(tool, tmpfs, &text).await?;
            println!("Copied to the Wayland clipboard");
        }
        Action::Dismiss(id) => {
            client.dismiss(id).await?;
            println!("Transfer dismissed");
        }
    }
    Ok(())
}
