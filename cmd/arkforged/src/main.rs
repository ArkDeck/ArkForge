//! `arkforged` — the ArkForge mechanics daemon.
//!
//! architecture.md 15.1/15.2. The public local endpoint is read-only; the
//! controller endpoint carries execution, admission and recovery assessment.
//!
//! Two sockets, two capabilities:
//!
//! - `public.sock` (0600): inspect, discover, probe, job status and guides;
//! - `controller.sock` (0600): the above plus import, execution and permits.

#![forbid(unsafe_code)]

use arkforge_ipc::contract::handshake_refusal;
use arkforge_ipc::framing::{read_frame, write_frame};
use arkforge_ipc::messages::{Hello, HelloAck, Request, Response};
use arkforge_ipc::{Api, PROTOCOL_MAJOR, PROTOCOL_MINOR, SessionKind, Status};
use arkforge_platform::{LocalChannel, LocalEndpoint, LocalListener, LocalStream};
use arkforged::{Clock, Service};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match run(&arguments) {
        Ok(()) => {}
        Err(message) => {
            eprintln!("arkforged: {message}");
            std::process::exit(1);
        }
    }
}

fn usage() -> String {
    concat!(
        "usage: arkforged --runtime-dir <dir> [--profile <file>]... [--transcript <file>]...\n",
        "                 [--pair-from-stdin <epoch>]\n",
        "\n",
        "  --runtime-dir      where the content store and sockets live\n",
        "  --profile          a DeviceProfile YAML document (repeatable)\n",
        "  --transcript       a golden transcript to serve as a replay transport (repeatable)\n",
        "  --pair-from-stdin  read the authority secret from stdin and monitor its liveness\n",
        "  RockUSB dispatch is always the native implementation compiled into arkforged.\n",
        "  --hardware-campaign <id>  run as a named DAYU200 acceptance campaign\n",
        "                     Without it a DAYU200 combination is hardwareGated and only\n",
        "                     assessments materialize, because a combination becomes\n",
        "                     productionVerified only after a real flash — which needs a\n",
        "                     plan, which needs this. The campaign is sealed into every\n",
        "                     plan digest it produces, so its receipts stay campaign\n",
        "                     evidence and cannot be read back as a support claim.\n",
        "\n",
        "Without --pair-from-stdin no authority is paired, and startExecution is\n",
        "unavailable. The secret is read from stdin rather than an argv or an\n",
        "environment variable, neither of which this process could erase after\n",
        "reading and both of which other processes can sometimes see.\n"
    )
    .to_string()
}

fn run(arguments: &[String]) -> Result<(), String> {
    let mut runtime_dir: Option<PathBuf> = None;
    let mut profile_paths: Vec<PathBuf> = Vec::new();
    let mut transcript_paths: Vec<PathBuf> = Vec::new();
    let mut pairing_epoch: Option<u64> = None;
    let mut hardware_campaign: Option<String> = None;

    let mut index = 0usize;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--runtime-dir" => {
                index += 1;
                runtime_dir = Some(PathBuf::from(arguments.get(index).ok_or_else(usage)?));
            }
            "--profile" => {
                index += 1;
                profile_paths.push(PathBuf::from(arguments.get(index).ok_or_else(usage)?));
            }
            "--transcript" => {
                index += 1;
                transcript_paths.push(PathBuf::from(arguments.get(index).ok_or_else(usage)?));
            }
            "--hardware-campaign" => {
                index += 1;
                let raw = arguments.get(index).ok_or_else(usage)?;
                if raw.trim().is_empty() {
                    return Err(
                        "--hardware-campaign needs a campaign identifier; an unnamed campaign is \
                         one nobody can hold to a result"
                            .into(),
                    );
                }
                hardware_campaign = Some(raw.clone());
            }
            "--pair-from-stdin" => {
                index += 1;
                let raw = arguments.get(index).ok_or_else(usage)?;
                pairing_epoch = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("{raw:?} is not a pairing epoch"))?,
                );
            }
            "--help" | "-h" => {
                print!("{}", usage());
                return Ok(());
            }
            other => return Err(format!("unknown argument {other:?}\n\n{}", usage())),
        }
        index += 1;
    }

    let runtime_dir = runtime_dir.ok_or_else(usage)?;
    std::fs::create_dir_all(&runtime_dir).map_err(|error| error.to_string())?;

    let mut profiles =
        arkforged::profiles::shipped().map_err(|(name, error)| format!("{name}: {error}"))?;
    for path in &profile_paths {
        let source = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let profile = arkforge_core::profile::load(&source)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        profiles.push(profile);
    }
    let mut transcripts = Vec::new();
    for path in &transcript_paths {
        transcripts.push(
            std::fs::read_to_string(path)
                .map_err(|error| format!("{}: {error}", path.display()))?,
        );
    }

    let mut service = Service::new(
        &runtime_dir.join("store"),
        profiles,
        transcripts,
        // Read per fact, not once here. A captured constant froze every
        // timestamp at launch and expired every admission it ever offered.
        Clock::System,
        hardware_campaign.as_deref(),
    )?;
    if let Some(campaign) = &hardware_campaign {
        // Said out loud at startup, next to the native backend identity.
        // A daemon that can execute writes on an unverified combination is
        // not the ordinary case, and an operator reading this log should not
        // have to infer it from the absence of a refusal later.
        println!(
            "maturity: hardware campaign {campaign} — DAYU200 plans are executable and their \
             receipts are campaign evidence, not a production support claim"
        );
    }
    if let Some(epoch) = pairing_epoch {
        service.pair_authority(arkforged::jobs::read_pairing_secret_from_stdin(epoch)?);
        spawn_authority_liveness_monitor();
    }
    let service = Arc::new(Mutex::new(service));

    let public_endpoint = LocalEndpoint::for_runtime(&runtime_dir, LocalChannel::Public);
    let controller_endpoint = LocalEndpoint::for_runtime(&runtime_dir, LocalChannel::Controller);
    let public = bind(&public_endpoint)?;
    let controller = bind(&controller_endpoint)?;
    println!(
        "arkforged {DAEMON_VERSION} listening: public={} controller={}",
        public_endpoint.display(),
        controller_endpoint.display()
    );
    // The dispatcher runs on its own thread and takes the service lock only
    // for the hand-off at either end. A partition write takes minutes; holding
    // the lock across one would stop the event stream reporting on it.
    let executable = std::env::current_exe()
        .map_err(|error| format!("cannot identify the running arkforged build: {error}"))?;
    let backend_digest = arkforged::dispatch::executable_digest(&executable)?;
    {
        let Ok(mut guard) = service.lock() else {
            return Err("the service lock is poisoned".into());
        };
        guard.bind_native_dispatcher(arkforge_engine::BoundToolchain {
            id: arkforge_core::ids::OpaqueId::new("arkforged-native-rockusb")
                .map_err(|error| error.to_string())?,
            backend_digest,
        });
    }
    println!(
        "dispatch: native RockUSB port \
         (TEST_UNIT_READY/READ_LBA/GPT/WRITE_LBA/DEVICE_RESET); \
         arkforged-build-sha256={backend_digest}"
    );
    let wake = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let dispatch_handle = Some(spawn_dispatcher(
        arkforged::dispatch::NativeRockUsbPort::new(),
        runtime_dir.join("store"),
        runtime_dir.join("work"),
        Arc::clone(&service),
        Arc::clone(&wake),
    ));

    {
        let Ok(guard) = service.lock() else {
            return Err("the service lock is poisoned".into());
        };
        let readiness = guard.readiness();
        if readiness.is_ready() {
            println!("execution: ready");
        } else {
            let blockers: Vec<&str> = readiness
                .standing_blockers()
                .iter()
                .map(|blocker| blocker.code())
                .collect();
            println!("execution: not ready ({})", blockers.join(", "));
        }
    }

    let public_service = Arc::clone(&service);
    let public_wake = Arc::clone(&wake);
    let handle = std::thread::spawn(move || {
        serve(public, SessionKind::Public, public_service, public_wake);
    });
    serve(controller, SessionKind::Controller, service, wake);
    let _ = handle.join();
    drop(dispatch_handle);
    Ok(())
}

fn spawn_authority_liveness_monitor() {
    std::thread::spawn(|| {
        let mut trailing = [0_u8; 1];
        let _ = io::stdin().read(&mut trailing);
        eprintln!("arkforged: paired authority liveness pipe closed; refusing orphaned service");
        std::process::exit(11);
    });
}

fn spawn_dispatcher<P>(
    port: P,
    store_root: PathBuf,
    work_root: PathBuf,
    dispatch_service: Arc<Mutex<Service>>,
    wake: Arc<(Mutex<bool>, std::sync::Condvar)>,
) -> std::thread::JoinHandle<()>
where
    P: arkforge_provider::rockchip_execute::RockUsbPort + Send + 'static,
{
    std::thread::spawn(move || {
        let mut dispatcher = arkforged::dispatch::Dispatcher::new(store_root, work_root, &port);
        loop {
            let (preparation, reconcile, work) = {
                let Ok(mut guard) = dispatch_service.lock() else {
                    return;
                };
                // The same sweep that feeds the dispatcher enforces the
                // control deadline, so a job whose authority went silent is
                // classified instead of parked forever.
                for job_id in guard.expire_stale_controls() {
                    eprintln!(
                        "arkforged: {job_id}: managed control expired unanswered; outcome \
                         classified unknown"
                    );
                }
                guard.refresh_pending_admissions();
                let preparation = guard.take_pending_preparation();
                let reconcile = if preparation.is_none() {
                    guard.take_pending_reconcile()
                } else {
                    None
                };
                let work = if preparation.is_none() && reconcile.is_none() {
                    guard.take_pending_dispatch()
                } else {
                    None
                };
                (preparation, reconcile, work)
            };
            if let Some(preparation) = preparation {
                dispatcher.prepare(&preparation);
                continue;
            }
            if let Some(reconcile) = reconcile {
                let outcome = dispatcher.reconcile_read_only(&reconcile);
                let Ok(mut guard) = dispatch_service.lock() else {
                    return;
                };
                if let Err(error) = guard.complete_reconcile(&reconcile, outcome) {
                    eprintln!(
                        "arkforged: recording read-only reconcile for {}: {error}",
                        reconcile.job_id
                    );
                }
                continue;
            }
            let Some(work) = work else {
                // Event-driven wake on controller activity with a 20ms ceiling
                // for USB rebind/deadline sweeps.
                let (lock, cvar) = &*wake;
                if let Ok(mut pending) = lock.lock() {
                    if !*pending {
                        let (mut g, _) = cvar
                            .wait_timeout(pending, std::time::Duration::from_millis(20))
                            .unwrap_or_else(|e| e.into_inner());
                        *g = false;
                    } else {
                        *pending = false;
                    }
                }
                continue;
            };
            let outcome = dispatcher.run(&work);
            let Ok(mut guard) = dispatch_service.lock() else {
                return;
            };
            if let Err(error) = guard.complete_dispatch(&work.job_id, outcome) {
                eprintln!("arkforged: recording {}: {error}", work.job_id);
            }
        }
    })
}

fn bind(endpoint: &LocalEndpoint) -> Result<LocalListener, String> {
    LocalListener::bind(endpoint).map_err(|error| format!("{}: {error}", endpoint.display()))
}

fn serve(
    mut listener: LocalListener,
    kind: SessionKind,
    service: Arc<Mutex<Service>>,
    wake: Arc<(Mutex<bool>, std::sync::Condvar)>,
) {
    loop {
        let stream = match listener.accept() {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("arkforged: accept failed: {error}");
                return;
            }
        };
        let service = Arc::clone(&service);
        let wake = Arc::clone(&wake);
        std::thread::spawn(move || {
            if let Err(error) = handle_connection(stream, kind, service, wake) {
                eprintln!("arkforged: {kind:?} connection ended: {error}");
            }
        });
    }
}

fn handle_connection(
    stream: LocalStream,
    kind: SessionKind,
    service: Arc<Mutex<Service>>,
    wake: Arc<(Mutex<bool>, std::sync::Condvar)>,
) -> Result<(), String> {
    let mut reader = stream.try_clone().map_err(|error| error.to_string())?;
    let mut writer = stream;

    // Handshake first: an unversioned peer never reaches a handler.
    let Some(frame) = read_frame(&mut reader).map_err(|error| error.to_string())? else {
        return Ok(());
    };
    let hello = Hello::decode(&frame).map_err(|error| error.to_string())?;
    let refusal = match handshake_refusal(hello.protocol_major, hello.protocol_minor) {
        None if hello.session_kind == kind => None,
        None => Some(format!(
            "this socket serves {kind:?} sessions, peer announced {:?}",
            hello.session_kind
        )),
        Some(message) => Some(message),
    };
    // Readiness is reported on the handshake so a client learns it before it
    // materializes a plan it could not run, rather than after creating a job.
    let readiness = {
        let Ok(guard) = service.lock() else {
            return Err("the service lock is poisoned".into());
        };
        guard.readiness().clone()
    };
    let ack = HelloAck {
        protocol_major: PROTOCOL_MAJOR,
        protocol_minor: PROTOCOL_MINOR,
        session_kind: kind,
        daemon_version: DAEMON_VERSION.to_string(),
        refusal: refusal.clone(),
        execution_ready: readiness.is_ready(),
        execution_blockers: readiness
            .standing_blockers()
            .iter()
            .map(|blocker| blocker.code().to_string())
            .collect(),
        toolchain_id: readiness
            .dispatcher
            .as_ref()
            .map(|tool| tool.id.to_string())
            .unwrap_or_default(),
        toolchain_sha256: readiness
            .dispatcher
            .as_ref()
            .map(|tool| tool.backend_digest.to_hex())
            .unwrap_or_default(),
    };
    write_frame(&mut writer, &ack.encode()).map_err(|error| error.to_string())?;
    if refusal.is_some() {
        return Ok(());
    }

    while let Some(frame) = read_frame(&mut reader).map_err(|error| error.to_string())? {
        let request = match Request::decode(&frame) {
            Ok(request) => request,
            Err(error) => {
                // A malformed request is answered, then the connection closes:
                // a peer that cannot frame a request cannot be trusted to frame
                // the next one either.
                let response = Response {
                    request_id: String::new(),
                    api: Api::InspectArtifact,
                    status: Status::InvalidArgument,
                    payload: arkforge_ipc::messages::ErrorBody {
                        code: "MALFORMED_REQUEST".into(),
                        message: error.to_string(),
                    }
                    .encode(),
                    stream_sequence: 0,
                    stream_end: true,
                };
                write_frame(&mut writer, &response.encode()).map_err(|e| e.to_string())?;
                return Ok(());
            }
        };

        let response = if request.api == Api::ImportArtifact && kind == SessionKind::Controller {
            let mut content = ContentStream::new(&mut reader);
            let mut guard = service.lock().map_err(|_| "service lock poisoned")?;
            guard.handle(kind, &request, Some(&mut content))
        } else {
            let mut guard = service.lock().map_err(|_| "service lock poisoned")?;
            guard.handle(kind, &request, None)
        };
        if kind == SessionKind::Controller {
            let (lock, cvar) = &*wake;
            if let Ok(mut pending) = lock.lock() {
                *pending = true;
                cvar.notify_one();
            }
        }
        write_frame(&mut writer, &response.encode()).map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Reads artifact content from the controller stream as a sequence of frames,
/// ending at a zero-length frame.
///
/// architecture.md 10.1 permits controller-only streaming for the first
/// version; what it forbids is the daemon reopening a path the caller named,
/// and this reads only from the already-authenticated connection.
struct ContentStream<'a> {
    source: &'a mut LocalStream,
    buffer: Vec<u8>,
    position: usize,
    finished: bool,
}

impl<'a> ContentStream<'a> {
    fn new(source: &'a mut LocalStream) -> Self {
        ContentStream {
            source,
            buffer: Vec::new(),
            position: 0,
            finished: false,
        }
    }
}

impl<'a> Read for ContentStream<'a> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.position == self.buffer.len() {
            if self.finished {
                return Ok(0);
            }
            match read_frame(self.source) {
                Ok(Some(frame)) if frame.is_empty() => {
                    self.finished = true;
                    return Ok(0);
                }
                Ok(Some(frame)) => {
                    self.buffer = frame;
                    self.position = 0;
                }
                Ok(None) => {
                    self.finished = true;
                    return Ok(0);
                }
                Err(error) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        error.to_string(),
                    ));
                }
            }
        }
        let count = (self.buffer.len() - self.position).min(out.len());
        out[..count].copy_from_slice(&self.buffer[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::usage;

    #[test]
    fn only_native_rockusb_is_exposed() {
        let text = usage();
        assert!(text.contains("always the native implementation"));
        for retired in [
            "--rockusb-port",
            "--rkdeveloptool",
            "vendor is migration-only",
        ] {
            assert!(
                !text.contains(retired),
                "retired surface returned: {retired}"
            );
        }
    }
}
