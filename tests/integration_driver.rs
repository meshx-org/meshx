//! The driver runner against a real render driver: tests/fixtures/drivers/echo,
//! built here for wasm32-unknown-unknown (`rustup target add
//! wasm32-unknown-unknown`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use meshx::driver::types::{
    DeploymentContext, DeprovisionRequest, DriverError, HealthRequest, HealthState, Identity,
    ProvisionRequest, ResourceDeclaration, ResourceRequest, Status, Subject, WorkloadDeclaration,
    WorkloadRequest,
};
use meshx::driver::{DriverHost, Limits, LogLevel, LogRecord};

/// The echo driver as a component, built once per test run.
fn echo() -> Vec<u8> {
    static COMPONENT: OnceLock<Vec<u8>> = OnceLock::new();
    COMPONENT
        .get_or_init(|| {
            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/drivers/echo");
            let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("driver-fixtures");
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let status = Command::new(cargo)
                .args([
                    "build",
                    "--quiet",
                    "--release",
                    "--locked",
                    "--target",
                    "wasm32-unknown-unknown",
                ])
                .arg("--manifest-path")
                .arg(source.join("Cargo.toml"))
                .env("CARGO_TARGET_DIR", &target)
                .env_remove("RUSTFLAGS")
                .env_remove("CARGO_ENCODED_RUSTFLAGS")
                .status()
                .expect("failed to run cargo");
            assert!(
                status.success(),
                "building the echo driver failed; is wasm32-unknown-unknown installed?"
            );
            let module =
                std::fs::read(target.join("wasm32-unknown-unknown/release/echo_driver.wasm"))
                    .expect("the echo driver was built");
            wit_component::ComponentEncoder::default()
                .module(&module)
                .and_then(|encoder| encoder.validate(true).encode())
                .expect("the echo driver becomes a component")
        })
        .clone()
}

fn context() -> DeploymentContext {
    DeploymentContext {
        target: "local".into(),
        organization: None,
        environment: None,
        environment_type: None,
        labels: vec![],
    }
}

fn declaration() -> ResourceDeclaration {
    ResourceDeclaration {
        uid: "res-1".into(),
        type_: "echo".into(),
        class: "default".into(),
        id: None,
    }
}

fn provision(params: &str) -> ProvisionRequest {
    ProvisionRequest {
        subject: Subject::Resource(ResourceRequest {
            declaration: declaration(),
            consumers: vec![],
            params: params.into(),
        }),
        context: context(),
        inputs: "{}".into(),
        state: None,
        shared: vec![],
    }
}

/// A host whose driver logs are collected.
fn host(limits: Limits) -> (DriverHost, Arc<Mutex<Vec<LogRecord>>>) {
    let logs = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&logs);
    let host = DriverHost::new(limits)
        .expect("a driver host")
        .with_log_sink(Arc::new(move |record: &LogRecord| {
            sink.lock().unwrap().push(record.clone());
        }));
    (host, logs)
}

#[tokio::test]
async fn describes_provisions_and_logs() -> anyhow::Result<()> {
    let (host, logs) = host(Limits::default());
    let driver = host.load("echo", echo()).await?;
    assert_eq!(driver.name(), "echo");

    let capabilities = driver.describe().await?;
    let [echo] = capabilities.types.as_slice() else {
        panic!("echo describes one type");
    };
    assert_eq!(echo.name, "echo");
    assert_eq!(echo.outputs, ["params"]);

    let result = driver
        .provision(provision(r#"{"hello":"world"}"#))
        .await?
        .expect("echo provisions resources");
    assert!(matches!(result.status, Status::Ready));
    assert_eq!(result.outputs.len(), 1);
    assert_eq!(result.outputs[0].name, "params");
    assert_eq!(result.outputs[0].value, r#"{"hello":"world"}"#);
    assert_eq!(result.state.as_deref(), Some(r#"{"seen":"res-1"}"#));

    let logs = logs.lock().unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].driver, "echo");
    assert!(matches!(logs[0].level, LogLevel::Info));
    assert_eq!(logs[0].message, "provisioning res-1");
    Ok(())
}

#[tokio::test]
async fn returns_the_drivers_own_errors_as_answers() -> anyhow::Result<()> {
    let (host, _) = host(Limits::default());
    let driver = host.load("echo", echo()).await?;
    let request = ProvisionRequest {
        subject: Subject::Workload(WorkloadRequest {
            declaration: WorkloadDeclaration {
                uid: "wl-1".into(),
                application: "app".into(),
                name: "web".into(),
                type_: "service".into(),
                class: "default".into(),
            },
            metadata: "{}".into(),
            spec: "{}".into(),
            components: vec![],
            service: None,
            files: None,
            bound_resources: vec![],
        }),
        ..provision("{}")
    };
    let answer = driver.provision(request).await?;
    assert!(
        matches!(answer, Err(DriverError::Failed(message)) if message.contains("resources only"))
    );
    Ok(())
}

#[tokio::test]
async fn deprovisions_and_reports_health() -> anyhow::Result<()> {
    let (host, _) = host(Limits::default());
    let driver = host.load("echo", echo()).await?;
    let removed = driver
        .deprovision(DeprovisionRequest {
            subject: Identity::Resource(declaration()),
            context: context(),
            inputs: "{}".into(),
            state: None,
            shared: vec![],
        })
        .await?
        .expect("deprovisioned");
    assert!(matches!(removed.status, Status::Ready));
    let health = driver
        .health(HealthRequest {
            subject: Identity::Resource(declaration()),
            context: context(),
            inputs: "{}".into(),
            state: None,
            shared: vec![],
        })
        .await?;
    assert!(matches!(health, Ok(HealthState::Unknown)));
    Ok(())
}

#[tokio::test]
async fn a_driver_that_never_returns_runs_out_of_time() -> anyhow::Result<()> {
    let (host, _) = host(Limits {
        timeout: Duration::from_millis(300),
        ..Limits::default()
    });
    let driver = host.load("echo", echo()).await?;
    let error = driver.provision(provision(r#""loop""#)).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("didn't finish `provision` within 300ms"),
        "{error:#}"
    );
    // The driver still answers the next call.
    assert!(driver.provision(provision("{}")).await?.is_ok());
    Ok(())
}

// A driver outlives the host that loaded it, and its calls are still timed.
#[test]
fn a_driver_runs_out_of_time_after_its_host_is_dropped() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let driver = runtime.block_on(async {
        let (host, _) = host(Limits {
            timeout: Duration::from_millis(300),
            ..Limits::default()
        });
        host.load("echo", echo()).await
    })?;
    // An untimed loop never yields, and would hang any runtime it ran on, so
    // it gets a thread of its own that the test can give up on.
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let result = runtime.block_on(driver.provision(provision(r#""loop""#)));
        let _ = sent.send(result.map(|_| ()));
    });
    let error = received
        .recv_timeout(Duration::from_secs(20))
        .expect("the call kept running past its deadline")
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("didn't finish `provision` within 300ms"),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn a_driver_that_allocates_without_end_runs_out_of_memory() -> anyhow::Result<()> {
    let (host, _) = host(Limits {
        max_memory_bytes: 32 * 1024 * 1024,
        ..Limits::default()
    });
    let driver = host.load("echo", echo()).await?;
    let error = driver.provision(provision(r#""grow""#)).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("driver `echo` failed in `provision`"),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn keeps_only_the_first_thousand_log_messages() -> anyhow::Result<()> {
    let (host, logs) = host(Limits::default());
    let driver = host.load("echo", echo()).await?;
    driver
        .provision(provision(r#""chatty""#))
        .await?
        .expect("echo answers");
    let logs = logs.lock().unwrap();
    assert_eq!(logs.len(), 1_001);
    assert_eq!(logs[999].message, "message 999");
    assert!(matches!(logs[1_000].level, LogLevel::Warn));
    assert!(logs[1_000].message.contains("dropping messages"));
    Ok(())
}

#[tokio::test]
async fn load_file_names_the_driver_after_the_file() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("echo-local.wasm");
    std::fs::write(&path, echo())?;
    let (host, _) = host(Limits::default());
    assert_eq!(host.load_file(&path).await?.name(), "echo-local");
    Ok(())
}
