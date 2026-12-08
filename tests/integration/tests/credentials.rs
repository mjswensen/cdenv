//! Packaged public-command credential workflow release contract.

#![cfg(feature = "credentials")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SECRET_MARKER: &str = "credential-marker-must-not-persist";
const AGENT_PUBLIC_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

fn unique_name(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    format!("{prefix}-{}-{nanos}", std::process::id())
}

// OpenSSH joins remote argv with spaces before the remote shell parses it.
// Keep the script a single argument to /bin/sh -c, including embedded quotes.
fn remote_script(script: &str) -> String {
    format!("'{}'", script.replace('\'', "'\\''"))
}

fn run(program: &Path, arguments: &[&str], environment: &[(&str, &Path)]) -> Output {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .env("CDENV_SECRET_MARKER", SECRET_MARKER);
    for (name, value) in environment {
        command.env(name, value);
    }
    command
        .output()
        .unwrap_or_else(|error| panic!("cannot start {}: {error}", program.display()))
}

fn require_success(output: &Output, operation: &str) {
    assert!(
        output.status.success(),
        "{operation} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output
            .stdout
            .windows(SECRET_MARKER.len())
            .any(|value| value == SECRET_MARKER.as_bytes())
            && !output
                .stderr
                .windows(SECRET_MARKER.len())
                .any(|value| value == SECRET_MARKER.as_bytes()),
        "{operation} disclosed the secret marker"
    );
}

fn wait_for_path(path: &Path, operation: &str) {
    for _ in 0..200 {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("{operation} did not create {}", path.display());
}

fn wait_for_path_removal(path: &Path, operation: &str) {
    for _ in 0..200 {
        if !path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("{operation} did not remove {}", path.display());
}

struct HttpsServer {
    child: Child,
    port: u16,
}

impl HttpsServer {
    fn start(root: &Path, project_root: &Path, credential: &Path) -> Self {
        let ready = root.join("https-server.ready");
        let mut child = Command::new(env!("CARGO_BIN_EXE_credential-https-server"))
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/fixtures/credential-tls/server.pem"
            ))
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/fixtures/credential-tls/server-key.pem"
            ))
            .arg(project_root)
            .arg(credential)
            .arg(&ready)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start controlled HTTPS server");
        for _ in 0..200 {
            if let Ok(value) = fs::read_to_string(&ready) {
                let port = value.parse().expect("HTTPS fixture port");
                return Self { child, port };
            }
            assert!(
                child.try_wait().expect("inspect HTTPS fixture").is_none(),
                "controlled HTTPS server exited before readiness"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("controlled HTTPS server did not become ready");
    }
}

impl Drop for HttpsServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Agent {
    child: Child,
    socket: PathBuf,
    public_key: PathBuf,
}

impl Agent {
    fn start(root: &Path) -> Self {
        let socket = root.join("host-agent.sock");
        let key = root.join("fixture-agent-key");
        let generated = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .expect("start ssh-keygen");
        assert!(generated.success(), "generate controlled agent key");
        let child = Self::start_process(&socket, &key);
        Self {
            child,
            socket,
            public_key: key.with_extension("pub"),
        }
    }

    fn restart_same_path(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
        self.child = Self::start_process(&self.socket, &self.public_key.with_extension(""));
    }

    fn start_process(socket: &Path, key: &Path) -> Child {
        let mut child = Command::new("ssh-agent")
            .args(["-D", "-a"])
            .arg(socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start controlled SSH agent");
        for _ in 0..200 {
            if socket.exists() {
                let added = Command::new("ssh-add")
                    .arg(key)
                    .env("SSH_AUTH_SOCK", socket)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .expect("start ssh-add");
                assert!(added.success(), "load controlled agent key");
                return child;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("controlled SSH agent did not create its socket");
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// Uses the production SSH implementation as a controlled Git origin; the client
// remains the container's real Git/OpenSSH using the forwarded host agent.
#[cfg(target_os = "linux")]
struct GitSshServer {
    child: Child,
    port: u16,
    public_key: String,
    repository: PathBuf,
}

#[cfg(target_os = "linux")]
impl GitSshServer {
    fn start(root: &Path, source: &Path, authorized_key: &Path) -> Self {
        let host_key = root.join("git-ssh-host-key");
        require_success(
            &run(
                Path::new("ssh-keygen"),
                &[
                    "-q",
                    "-t",
                    "ed25519",
                    "-N",
                    "",
                    "-f",
                    host_key.to_str().expect("host key"),
                ],
                &[],
            ),
            "generate Git SSH host key",
        );
        let repository = root.join("origin.git");
        require_success(
            &run(
                Path::new("git"),
                &[
                    "clone",
                    "--bare",
                    source.to_str().expect("source"),
                    repository.to_str().expect("origin"),
                ],
                &[],
            ),
            "create Git SSH origin",
        );
        let environment =
            cdenv_agent::capture_environment(&cdenv_agent::EnvironmentCaptureRequest {
                generation: "credential-git-ssh".to_owned(),
                state_directory: root.join("git-ssh-state").display().to_string(),
                probe: cdenv_agent::EnvironmentProbe::None,
                remote_environment: std::collections::BTreeMap::new(),
            })
            .expect("Git SSH environment");
        let key = root.join("git-ssh-authorized-key");
        fs::copy(authorized_key, &key).expect("authorized key");
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).expect("key mode");
        let ready = root.join("git-ssh-ready");
        let child = Command::new(env!("CARGO_BIN_EXE_credential-ssh-server"))
            .arg(&host_key)
            .arg(&key)
            .arg(environment.snapshot_path)
            .arg(root)
            .arg(&ready)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("Git SSH fixture");
        let mut server = Self {
            child,
            port: 0,
            public_key: fs::read_to_string(host_key.with_extension("pub"))
                .expect("host public key"),
            repository,
        };
        wait_for_path(&ready, "Git SSH fixture readiness");
        server.port = fs::read_to_string(ready)
            .expect("ready port")
            .parse()
            .expect("port");
        server
    }
}

#[cfg(target_os = "linux")]
impl Drop for GitSshServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn create_repository(root: &Path, agent_public_key: &Path) -> PathBuf {
    let repository = root.join("repository");
    fs::create_dir_all(repository.join(".devcontainer")).expect("repository directory");
    fs::copy(
        agent_public_key,
        repository.join(".devcontainer/fixture-agent-key.pub"),
    )
    .expect("copy fixture agent public key");
    fs::write(
        repository.join(".devcontainer/devcontainer.json"),
        r#"{
  "name": "credential-release-gate",
  "image": "buildpack-deps:trixie",
  "runArgs": ["--add-host", "credential.test:host-gateway"],
  "workspaceFolder": "/workspaces/credential-release-gate",
  "onCreateCommand": ["/bin/sh", "-c", "test -S \"$SSH_AUTH_SOCK\" && printf first-hook > .credential-first-hook"],
  "postStartCommand": ["/bin/sh", "-c", "test -S \"$SSH_AUTH_SOCK\" && printf detached > .credential-detached"],
  "postAttachCommand": ["/bin/sh", "-c", "test -S \"$SSH_AUTH_SOCK\" && printf post-attach > .credential-post-attach"]
}
"#,
    )
    .expect("devcontainer config");
    require_success(
        &Command::new("git")
            .args(["init", "--initial-branch", "main"])
            .arg(&repository)
            .output()
            .expect("git init"),
        "git init",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&repository)
            .args(["config", "user.name", "Credential Gate"])
            .output()
            .expect("git config name"),
        "git config name",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&repository)
            .args(["config", "user.email", "gate@example.invalid"])
            .output()
            .expect("git config email"),
        "git config email",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&repository)
            .args(["add", ".devcontainer"])
            .output()
            .expect("git add"),
        "git add",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&repository)
            .args(["commit", "-m", "fixture"])
            .output()
            .expect("git commit"),
        "git commit",
    );
    repository
}

fn contains_bytes(root: &Path, marker: &[u8]) -> bool {
    fn visit(path: &Path, marker: &[u8]) -> bool {
        let Ok(entries) = fs::read_dir(path) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                if visit(&path, marker) {
                    return true;
                }
            } else if metadata.is_file()
                && fs::read(&path)
                    .is_ok_and(|bytes| bytes.windows(marker.len()).any(|window| window == marker))
            {
                return true;
            }
        }
        false
    }
    visit(root, marker)
}

fn contains_marker(root: &Path) -> bool {
    contains_bytes(root, SECRET_MARKER.as_bytes())
}

#[test]
fn credential_traceability_manifest_is_nonempty_and_names_public_workflows() {
    let manifest: serde_json::Value =
        serde_json::from_slice(include_bytes!("../fixtures/credential-coverage.json"))
            .expect("credential traceability JSON");
    let scenarios = manifest["scenarios"].as_array().expect("scenario array");
    let criteria = manifest["issue68Acceptance"]
        .as_array()
        .expect("criteria array");

    assert!(scenarios.len() >= 10 && criteria.len() >= 10);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the authenticated smart-HTTP sequence remains explicit and auditable"
)]
fn packaged_git_https_paths_accounts_submodule_rotation_and_helper_isolation() {
    const FIRST_TOKEN: &str = "credential-https-secret-one";
    const SECOND_TOKEN: &str = "credential-https-secret-two";
    const DEPENDENCY_TOKEN: &str = "credential-https-dependency-secret";

    let binary = PathBuf::from(
        std::env::var_os("CDENV_CREDENTIAL_TEST_BINARY")
            .expect("xtask must provide the packaged cdenv binary"),
    );
    require_success(
        &run(&binary, &["__validate-artifacts"], &[]),
        "artifact validation",
    );
    let shared_host_directory = std::env::var_os("CDENV_INTEGRATION_SHARED_TMP")
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let temporary = tempfile::Builder::new()
        .prefix("cdenv-credential-https-")
        .tempdir_in(shared_host_directory)
        .expect("temporary HTTPS workflow");
    let home = temporary.path().join("home");
    fs::create_dir(&home).expect("host home");
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("host home mode");
    let host_credentials = temporary.path().join("host-credentials");
    let server_credentials = temporary.path().join("server-credentials");
    let initial_credentials = format!(
        "team/repo.git\talice\t{FIRST_TOKEN}\nteam/dependency.git\tbob\t{DEPENDENCY_TOKEN}\n"
    );
    fs::write(&host_credentials, &initial_credentials).expect("initial host credentials");
    fs::write(&server_credentials, &initial_credentials).expect("initial server credentials");
    for path in [&host_credentials, &server_credentials] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("credential mode");
    }
    let helper = temporary.path().join("host-helper");
    fs::write(
        &helper,
        format!(
            "#!/bin/sh\n[ \"$1\" = get ] || exit 0\npath=\nwhile IFS='=' read -r key value; do [ \"$key\" = path ] && path=$value; done\nawk -F '\\t' -v path=\"$path\" '$1 == path {{ printf \"username=%s\\npassword=%s\\n\", $2, $3; found=1 }} END {{ exit !found }}' '{}'\n",
            host_credentials.display()
        ),
    )
    .expect("host helper");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).expect("helper mode");
    fs::write(
        home.join(".gitconfig"),
        format!(
            "[credential]\n\thelper = !{}\n\tuseHttpPath = true\n",
            helper.display()
        ),
    )
    .expect("host Git config");

    let project_root = temporary.path().join("smart-http");
    let bare = project_root.join("team/repo.git");
    fs::create_dir_all(bare.parent().expect("bare parent")).expect("smart HTTP root");
    require_success(
        &Command::new("git")
            .args(["init", "--bare", "--initial-branch", "main"])
            .arg(&bare)
            .output()
            .expect("initialize bare repository"),
        "initialize smart-HTTP bare repository",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&bare)
            .args(["config", "http.receivepack", "true"])
            .output()
            .expect("enable authenticated push"),
        "enable authenticated smart-HTTP push",
    );
    let dependency_bare = project_root.join("team/dependency.git");
    require_success(
        &Command::new("git")
            .args(["init", "--bare", "--initial-branch", "main"])
            .arg(&dependency_bare)
            .output()
            .expect("initialize dependency repository"),
        "initialize smart-HTTP dependency repository",
    );
    let dependency_seed = temporary.path().join("dependency-seed");
    require_success(
        &Command::new("git")
            .args(["init", "--initial-branch", "main"])
            .arg(&dependency_seed)
            .output()
            .expect("initialize dependency seed"),
        "initialize dependency seed",
    );
    fs::write(
        dependency_seed.join("dependency.txt"),
        "private submodule\n",
    )
    .expect("dependency file");
    for (key, value) in [
        ("user.name", "Credential Dependency Gate"),
        ("user.email", "dependency-gate@example.invalid"),
    ] {
        require_success(
            &Command::new("git")
                .args(["-C"])
                .arg(&dependency_seed)
                .args(["config", key, value])
                .output()
                .expect("configure dependency seed"),
            "configure dependency seed",
        );
    }
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&dependency_seed)
            .args(["add", "dependency.txt"])
            .output()
            .expect("add dependency seed"),
        "add dependency seed",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&dependency_seed)
            .args(["commit", "-m", "dependency seed"])
            .output()
            .expect("commit dependency seed"),
        "commit dependency seed",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&dependency_seed)
            .args(["push"])
            .arg(&dependency_bare)
            .arg("main")
            .output()
            .expect("push dependency seed"),
        "push dependency seed",
    );

    let server = HttpsServer::start(temporary.path(), &project_root, &server_credentials);
    let origin = format!("https://credential.test:{}", server.port);
    let seed = temporary.path().join("seed");
    require_success(
        &Command::new("git")
            .args(["init", "--initial-branch", "main"])
            .arg(&seed)
            .output()
            .expect("initialize seed"),
        "initialize HTTPS seed",
    );
    fs::write(seed.join("private.txt"), "controlled private repository\n").expect("seed file");
    for (key, value) in [
        ("user.name", "Credential HTTPS Gate"),
        ("user.email", "https-gate@example.invalid"),
    ] {
        require_success(
            &Command::new("git")
                .args(["-C"])
                .arg(&seed)
                .args(["config", key, value])
                .output()
                .expect("configure seed"),
            "configure HTTPS seed",
        );
    }
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&seed)
            .args(["add", "private.txt"])
            .output()
            .expect("add seed"),
        "add HTTPS seed",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&seed)
            .args(["-c", "protocol.file.allow=always", "submodule", "add"])
            .arg(&dependency_bare)
            .arg("vendor/private")
            .output()
            .expect("add private submodule"),
        "add private submodule",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&seed)
            .args([
                "config",
                "-f",
                ".gitmodules",
                "submodule.vendor/private.url",
                &format!("{origin}/team/dependency.git"),
            ])
            .output()
            .expect("configure private submodule URL"),
        "configure private submodule URL",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&seed)
            .args(["add", ".gitmodules", "vendor/private"])
            .output()
            .expect("add private submodule metadata"),
        "add private submodule metadata",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&seed)
            .args(["commit", "-m", "seed"])
            .output()
            .expect("commit seed"),
        "commit HTTPS seed",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&seed)
            .args(["push"])
            .arg(&bare)
            .arg("main")
            .output()
            .expect("push seed"),
        "push HTTPS seed",
    );

    let repository = temporary.path().join("repository");
    fs::create_dir_all(repository.join(".devcontainer")).expect("HTTPS source repository");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/credential-tls/ca.pem"
        ),
        repository.join(".devcontainer/ca.pem"),
    )
    .expect("copy controlled CA");
    fs::write(
        repository.join(".devcontainer/devcontainer.json"),
        format!(
            r#"{{
  "name": "credential-https-gate",
  "image": "buildpack-deps:trixie",
  "workspaceFolder": "/workspaces/credential-https-gate",
  "runArgs": ["--add-host", "credential.test:host-gateway", "--add-host", "denied.test:host-gateway"],
  "remoteEnv": {{"GIT_SSL_CAINFO": "/workspaces/credential-https-gate/.devcontainer/ca.pem"}},
  "onCreateCommand": ["/bin/sh", "-c", "git clone --recurse-submodules '{origin}/team/repo.git' https-checkout && test -f https-checkout/private.txt && test -f https-checkout/vendor/private/dependency.txt"]
}}
"#
        ),
    )
    .expect("HTTPS devcontainer config");
    require_success(
        &Command::new("git")
            .args(["init", "--initial-branch", "main"])
            .arg(&repository)
            .output()
            .expect("initialize HTTPS source"),
        "initialize HTTPS source",
    );
    for (key, value) in [
        ("user.name", "Credential HTTPS Gate"),
        ("user.email", "https-gate@example.invalid"),
    ] {
        require_success(
            &Command::new("git")
                .args(["-C"])
                .arg(&repository)
                .args(["config", key, value])
                .output()
                .expect("configure HTTPS source"),
            "configure HTTPS source",
        );
    }
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&repository)
            .args(["add", ".devcontainer"])
            .output()
            .expect("add HTTPS source"),
        "add HTTPS source",
    );
    require_success(
        &Command::new("git")
            .args(["-C"])
            .arg(&repository)
            .args(["commit", "-m", "HTTPS fixture"])
            .output()
            .expect("commit HTTPS source"),
        "commit HTTPS source",
    );

    let root = temporary.path().join("cdenv-root");
    let workspace = unique_name("credential-https");
    let root_text = root.to_str().expect("root text");
    let repository_text = repository.to_str().expect("repository text");
    let environment = [("HOME", home.as_path())];
    require_success(
        &run(
            &binary,
            &[
                "--root",
                root_text,
                "credentials",
                "enable",
                &workspace,
                "git-https",
                "--host",
                &origin,
            ],
            &environment,
        ),
        "stage HTTPS permission",
    );
    require_success(
        &run(
            &binary,
            &[
                "--root",
                root_text,
                "--no-modify-ssh-config",
                "create",
                repository_text,
                "--name",
                &workspace,
            ],
            &environment,
        ),
        "create with authenticated first-hook clone",
    );

    let first_push = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script(
                "git -C https-checkout config user.name gate && git -C https-checkout config user.email gate@example.invalid && printf first > https-checkout/first && git -C https-checkout add first && git -C https-checkout commit -m first && git -C https-checkout push origin HEAD:main",
            ),
        ],
        &environment,
    );
    require_success(&first_push, "authenticated HTTPS push");
    let rotated_credentials = format!(
        "team/repo.git\talice\t{SECOND_TOKEN}\nteam/dependency.git\tbob\t{DEPENDENCY_TOKEN}\n"
    );
    fs::write(&server_credentials, &rotated_credentials).expect("rotate server credential");
    let stale = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script("git -C https-checkout fetch origin"),
        ],
        &environment,
    );
    assert!(
        !stale.status.success(),
        "stale token unexpectedly authenticated"
    );
    assert!(
        !stale
            .stdout
            .windows(FIRST_TOKEN.len())
            .any(|value| value == FIRST_TOKEN.as_bytes())
    );
    assert!(
        !stale
            .stderr
            .windows(FIRST_TOKEN.len())
            .any(|value| value == FIRST_TOKEN.as_bytes())
    );
    fs::write(&host_credentials, &rotated_credentials).expect("refresh host credential");
    let rotated = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script(
                "git -C https-checkout fetch origin && git -C https-checkout/vendor/private fetch origin && printf second > https-checkout/second && git -C https-checkout add second && git -C https-checkout commit -m second && git -C https-checkout push origin HEAD:main",
            ),
        ],
        &environment,
    );
    require_success(
        &rotated,
        "stale-token recovery and rotated HTTPS fetch and push",
    );

    let helper_isolation_command = format!(
        r#"cd https-checkout && printf '%s\n' '#!/bin/sh' 'printf "native-%s\n" "$1" >> ../native-helper.log' 'cat >/dev/null' '[ "$1" = get ] && printf "username=native\npassword=native-token\n"' > .native-helper && chmod 700 .native-helper && git config --add credential.helper '!./.native-helper' && cp .git/config ../native-config.before && result=$(printf 'protocol=https\nhost=credential.test:{}\npath=team/repo.git\n\n' | git credential fill) && printf '%s\n' "$result" | grep -q '^username=alice$' && printf '%s\n\n' "$result" | git credential approve && printf '%s\n\n' "$result" | git credential reject && cmp .git/config ../native-config.before && test ! -e ../native-helper.log"#,
        server.port
    );
    let helper_isolation = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script(&helper_isolation_command),
        ],
        &environment,
    );
    require_success(
        &helper_isolation,
        "lookup/approve/store native-helper isolation and configuration preservation",
    );
    let denied_url = format!("https://denied.test:{}/team/repo.git", server.port);
    let denied_command =
        format!("if git ls-remote '{denied_url}' >/dev/null 2>&1; then exit 31; fi");
    require_success(
        &run(
            &binary,
            &[
                "--root",
                root_text,
                "ssh",
                &workspace,
                "--",
                "/bin/sh",
                "-c",
                &remote_script(&denied_command),
            ],
            &environment,
        ),
        "denied additional HTTPS origin",
    );
    assert!(!contains_bytes(&root, FIRST_TOKEN.as_bytes()));
    assert!(!contains_bytes(&root, SECOND_TOKEN.as_bytes()));
    assert!(!contains_bytes(&root, DEPENDENCY_TOKEN.as_bytes()));
    assert!(!contains_bytes(&repository, FIRST_TOKEN.as_bytes()));
    assert!(!contains_bytes(&repository, SECOND_TOKEN.as_bytes()));
    assert!(!contains_bytes(&repository, DEPENDENCY_TOKEN.as_bytes()));
    require_success(
        &run(
            &binary,
            &["--root", root_text, "down", &workspace],
            &environment,
        ),
        "HTTPS fixture down",
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the packaged public-command sequence remains explicit and auditable"
)]
fn packaged_commands_cover_lifecycle_sessions_recovery_and_revocation() {
    let binary = PathBuf::from(
        std::env::var_os("CDENV_CREDENTIAL_TEST_BINARY")
            .expect("xtask must provide the packaged cdenv binary"),
    );
    require_success(
        &run(&binary, &["__validate-artifacts"], &[]),
        "artifact validation",
    );

    let shared_host_directory = std::env::var_os("CDENV_INTEGRATION_SHARED_TMP")
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let temporary = tempfile::Builder::new()
        .prefix("cdenv-credential-workflow-")
        .tempdir_in(shared_host_directory)
        .expect("temporary workflow");
    let root = temporary.path().join("cdenv-root");
    let home = temporary.path().join("home");
    fs::create_dir(&home).expect("host home");
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("host home mode");
    let mut agent = Agent::start(temporary.path());
    let agent_socket = agent.socket.clone();
    let repository = create_repository(temporary.path(), &agent.public_key);
    #[cfg(target_os = "linux")]
    let git_ssh = GitSshServer::start(temporary.path(), &repository, &agent.public_key);
    let workspace = unique_name("credential-gate");
    let root_text = root.to_str().expect("root text");
    let repository_text = repository.to_str().expect("repository text");
    let socket_text = agent.socket.to_str().expect("socket text");
    let environment = [
        ("HOME", home.as_path()),
        ("SSH_AUTH_SOCK", agent_socket.as_path()),
    ];

    let enable = run(
        &binary,
        &[
            "--root",
            root_text,
            "credentials",
            "enable",
            &workspace,
            "ssh-agent",
            "--socket",
            socket_text,
        ],
        &environment,
    );
    require_success(&enable, "staged credential enable");
    let create = run(
        &binary,
        &[
            "--root",
            root_text,
            "--no-modify-ssh-config",
            "create",
            repository_text,
            "--name",
            &workspace,
        ],
        &environment,
    );
    require_success(&create, "credential create");

    let checkout = root
        .join("workspaces")
        .join(&workspace)
        .join("checkout")
        .join(&workspace);
    assert_eq!(
        fs::read(checkout.join(".credential-first-hook")).expect("first hook marker"),
        b"first-hook"
    );
    let detached_marker = checkout.join(".credential-detached");
    wait_for_path(&detached_marker, "detached credential lifecycle");
    assert_eq!(
        fs::read(&detached_marker).expect("detached marker"),
        b"detached"
    );
    let ssh = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script("test -S \"$SSH_AUTH_SOCK\" && printf ssh-managed"),
        ],
        &environment,
    );
    require_success(&ssh, "managed SSH command");
    assert_eq!(ssh.stdout, b"ssh-managed");
    assert_eq!(
        fs::read(checkout.join(".credential-post-attach")).expect("postAttach marker"),
        b"post-attach"
    );
    let signing = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script(
                "printf agent-signing > .credential-signing-message && ssh-keygen -Y sign -f .devcontainer/fixture-agent-key.pub -n cdenv .credential-signing-message >/dev/null 2>&1 && test -s .credential-signing-message.sig",
            ),
        ],
        &environment,
    );
    require_success(&signing, "managed agent signing");
    let allowed_signers = temporary.path().join("allowed-signers");
    fs::write(
        &allowed_signers,
        format!(
            "fixture {}",
            fs::read_to_string(&agent.public_key).expect("agent public key")
        ),
    )
    .expect("allowed signers");
    let message =
        fs::File::open(checkout.join(".credential-signing-message")).expect("signed message");
    let verified = Command::new("ssh-keygen")
        .args(["-Y", "verify", "-f"])
        .arg(&allowed_signers)
        .args(["-I", "fixture", "-n", "cdenv", "-s"])
        .arg(checkout.join(".credential-signing-message.sig"))
        .stdin(message)
        .output()
        .expect("verify managed agent signature");
    require_success(&verified, "managed agent signature verification");

    #[cfg(target_os = "linux")]
    {
        let script = format!(
            r#"set -eu
mkdir -p .credential-git-ssh
printf 'credential-origin %s\n' '{host_key}' > .credential-git-ssh/known_hosts
export GIT_SSH_COMMAND="ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=yes -o GlobalKnownHostsFile=/dev/null -o UserKnownHostsFile=$PWD/.credential-git-ssh/known_hosts -o HostKeyAlias=credential-origin"
git clone 'ssh://cdenv@credential.test:{port}{repository}' .credential-git-ssh/clone
git -C .credential-git-ssh/clone -c user.name=Gate -c user.email=gate@example.invalid commit --allow-empty -m pushed
git -C .credential-git-ssh/clone push origin HEAD:refs/heads/credential-pushed
git -C .credential-git-ssh/clone fetch origin credential-pushed
: > .credential-git-ssh/known_hosts
if git -C .credential-git-ssh/clone ls-remote origin > .credential-git-ssh/rejected 2>&1; then exit 1; fi
grep -q 'Host key verification failed' .credential-git-ssh/rejected
printf 'credential-origin %s\n' "$(cat .devcontainer/fixture-agent-key.pub)" > .credential-git-ssh/known_hosts
if git -C .credential-git-ssh/clone ls-remote origin > .credential-git-ssh/rejected 2>&1; then exit 1; fi
grep -q 'Host key verification failed' .credential-git-ssh/rejected
"#,
            host_key = git_ssh.public_key.trim(),
            port = git_ssh.port,
            repository = git_ssh.repository.display(),
        );
        require_success(
            &run(
                &binary,
                &[
                    "--root",
                    root_text,
                    "ssh",
                    &workspace,
                    "--",
                    "/bin/sh",
                    "-c",
                    &remote_script(&script),
                ],
                &environment,
            ),
            "Git-over-SSH clone/fetch/push and strict unknown/changed host-key rejection",
        );
    }

    // An available agent with no identities is distinct from a missing backend.
    // Exercise the real forwarded protocol, then restore the same agent without
    // restarting the workspace or bridge.
    require_success(
        &run(Path::new("ssh-add"), &["-D"], &environment),
        "remove controlled host-agent identities",
    );
    let empty_agent = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script("LC_ALL=C ssh-add -L"),
        ],
        &environment,
    );
    assert_eq!(
        empty_agent.status.code(),
        Some(1),
        "empty agent exit status"
    );
    assert!(
        String::from_utf8_lossy(&empty_agent.stdout).contains("The agent has no identities."),
        "empty agent did not return the authenticated empty identity response"
    );
    require_success(
        &run(
            Path::new("ssh-add"),
            &[agent
                .public_key
                .with_extension("")
                .to_str()
                .expect("fixture key path")],
            &environment,
        ),
        "restore controlled host-agent identity",
    );
    require_success(
        &run(
            &binary,
            &[
                "--root",
                root_text,
                "ssh",
                &workspace,
                "--",
                "/bin/sh",
                "-c",
                &remote_script("ssh-add -L | grep -q '^ssh-ed25519 '"),
            ],
            &environment,
        ),
        "host SSH-agent recovery after empty identity response",
    );

    agent.restart_same_path();
    let refreshed_agent = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script("ssh-add -L | grep -q '^ssh-ed25519 '"),
        ],
        &environment,
    );
    require_success(
        &refreshed_agent,
        "same-path host SSH-agent restart without workspace restart",
    );
    let _ = agent.child.kill();
    let _ = agent.child.wait();
    let unavailable_agent = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script("ssh-add -L"),
        ],
        &environment,
    );
    assert!(
        !unavailable_agent.status.success(),
        "unavailable host agent unexpectedly served an identity"
    );
    assert!(
        !unavailable_agent
            .stderr
            .windows(SECRET_MARKER.len())
            .any(|value| value == SECRET_MARKER.as_bytes())
    );
    agent.restart_same_path();
    require_success(
        &run(
            &binary,
            &[
                "--root",
                root_text,
                "ssh",
                &workspace,
                "--",
                "/bin/sh",
                "-c",
                &remote_script("ssh-add -L | grep -q '^ssh-ed25519 '"),
            ],
            &environment,
        ),
        "host SSH-agent recovery after backend unavailability",
    );

    let ssh_config = root.join("ssh/config");
    let ssh_config_text = ssh_config.to_str().expect("SSH config text");
    let host = format!("{workspace}.cdenv");
    let non_pty = run(
        Path::new("ssh"),
        &[
            "-F",
            ssh_config_text,
            "-T",
            &host,
            "test ! -t 0 && test ! -t 1 && test -S \"$SSH_AUTH_SOCK\" && printf non-pty",
        ],
        &environment,
    );
    require_success(&non_pty, "non-PTY OpenSSH child");
    assert_eq!(non_pty.stdout, b"non-pty");
    let pty = run(
        Path::new("ssh"),
        &[
            "-F",
            ssh_config_text,
            "-tt",
            &host,
            "test -t 0 && test -t 1 && test -S \"$SSH_AUTH_SOCK\" && printf pty",
        ],
        &environment,
    );
    require_success(&pty, "PTY OpenSSH child");
    assert!(pty.stdout.windows(3).any(|value| value == b"pty"));

    let mut concurrent = Vec::new();
    for _ in 0..4 {
        concurrent.push(
            Command::new(&binary)
                .args([
                    "--root",
                    root_text,
                    "ssh",
                    &workspace,
                    "--",
                    "/bin/sh",
                    "-c",
                    &remote_script("test -S \"$SSH_AUTH_SOCK\" && sleep 0.2"),
                ])
                .env("HOME", &home)
                .env("SSH_AUTH_SOCK", &agent.socket)
                .env("CDENV_SECRET_MARKER", SECRET_MARKER)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start concurrent managed SSH child"),
        );
    }
    for child in concurrent {
        require_success(
            &child.wait_with_output().expect("concurrent SSH output"),
            "concurrent managed SSH child",
        );
    }

    let status = run(
        &binary,
        &[
            "--root",
            root_text,
            "credentials",
            "status",
            &workspace,
            "--json",
        ],
        &environment,
    );
    require_success(&status, "credential status");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&status.stdout).expect("status JSON")["transport"],
        "healthy"
    );

    require_success(
        &run(
            &binary,
            &["--root", root_text, "down", &workspace],
            &environment,
        ),
        "credential down",
    );
    require_success(
        &run(
            &binary,
            &["--root", root_text, "up", &workspace],
            &environment,
        ),
        "credential up",
    );
    require_success(
        &run(
            &binary,
            &["--root", root_text, "rebuild", &workspace, "--no-cache"],
            &environment,
        ),
        "credential rebuild",
    );

    let supervisor_state = root
        .join("workspaces")
        .join(&workspace)
        .join("runtime/supervisor.json");
    let supervisor: serde_json::Value =
        serde_json::from_slice(&fs::read(&supervisor_state).expect("supervisor state"))
            .expect("supervisor state JSON");
    let supervisor_pid = supervisor["pid"]
        .as_u64()
        .expect("supervisor PID")
        .to_string();
    require_success(
        &Command::new("kill")
            .args(["-KILL", &supervisor_pid])
            .output()
            .expect("kill supervisor"),
        "controlled supervisor loss",
    );
    std::thread::sleep(Duration::from_millis(100));
    require_success(
        &run(
            &binary,
            &["--root", root_text, "up", &workspace],
            &environment,
        ),
        "explicit up after supervisor loss",
    );
    require_success(
        &run(
            &binary,
            &[
                "--root",
                root_text,
                "ssh",
                &workspace,
                "--",
                "/bin/sh",
                "-c",
                &remote_script("test -S \"$SSH_AUTH_SOCK\""),
            ],
            &environment,
        ),
        "credential recovery after supervisor loss",
    );

    let old_client_ready = checkout.join(".credential-old-client");
    let old_client = Command::new(&binary)
        .args([
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script("test -S \"$SSH_AUTH_SOCK\" || exit 20; printf ready > .credential-old-client; sleep 1; printf survived > .credential-old-client-survived"),
        ])
        .env("HOME", &home)
        .env("SSH_AUTH_SOCK", &agent.socket)
        .env("CDENV_SECRET_MARKER", SECRET_MARKER)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start old credential client");
    wait_for_path(&old_client_ready, "old credential client readiness");
    require_success(
        &run(
            &binary,
            &[
                "--root",
                root_text,
                "credentials",
                "disable",
                &workspace,
                "ssh-agent",
            ],
            &environment,
        ),
        "credential revocation",
    );
    require_success(
        &old_client.wait_with_output().expect("old client output"),
        "unrelated old SSH client survival",
    );
    assert_eq!(
        fs::read(checkout.join(".credential-old-client-survived"))
            .expect("old client survival marker"),
        b"survived"
    );
    let revoked = run(
        &binary,
        &[
            "--root",
            root_text,
            "ssh",
            &workspace,
            "--",
            "/bin/sh",
            "-c",
            &remote_script("test -z \"${SSH_AUTH_SOCK+x}\""),
        ],
        &environment,
    );
    require_success(&revoked, "revoked SSH environment");
    assert!(!contains_marker(&root));

    require_success(
        &run(
            &binary,
            &["--root", root_text, "down", &workspace],
            &environment,
        ),
        "final down",
    );
}

// Every SSH child in these scenarios has an outer deadline so a regression in
// broker cancellation fails the gate instead of hanging its runner.
struct BoundedChild(Option<Child>);

impl BoundedChild {
    fn finish(self, limit: Duration) -> Output {
        self.try_finish(limit)
            .unwrap_or_else(|| panic!("public command exceeded {limit:?}"))
    }

    fn try_finish(mut self, limit: Duration) -> Option<Output> {
        let deadline = Instant::now() + limit;
        loop {
            if self
                .0
                .as_mut()?
                .try_wait()
                .expect("inspect public command")
                .is_some()
            {
                return Some(
                    self.0
                        .take()
                        .expect("child")
                        .wait_with_output()
                        .expect("public command output"),
                );
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for BoundedChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct AgentWorkflow {
    binary: PathBuf,
    root: PathBuf,
    home: PathBuf,
    workspace: String,
    checkout: PathBuf,
}

impl AgentWorkflow {
    fn create(directory: &Path, key: &Path, selected: &Path, automatic: &Path) -> Self {
        Self::build(directory, key, selected, automatic, None, |_, _, _| {})
    }

    /// A workspace that will outlive revocation of its SSH-agent grant. Its
    /// `postAttachCommand` must not require the agent, because the hook reruns
    /// on the first attach after supervisor recovery and would otherwise
    /// (correctly) fail once the grant is revoked.
    fn revocable(
        directory: &Path,
        key: &Path,
        selected: &Path,
        automatic: &Path,
        origin: &str,
    ) -> Self {
        Self::build(
            directory,
            key,
            selected,
            automatic,
            Some(origin),
            |_, _, config| {
                config["postAttachCommand"] = serde_json::json!([
                    "/bin/sh",
                    "-c",
                    "printf post-attach > .credential-post-attach"
                ]);
            },
        )
    }

    fn build(
        directory: &Path,
        key: &Path,
        selected: &Path,
        automatic: &Path,
        origin: Option<&str>,
        configure: impl FnOnce(&Path, &str, &mut serde_json::Value),
    ) -> Self {
        let binary = PathBuf::from(
            std::env::var_os("CDENV_CREDENTIAL_TEST_BINARY")
                .expect("xtask must provide the packaged cdenv binary"),
        );
        require_success(
            &run(&binary, &["__validate-artifacts"], &[]),
            "artifact validation",
        );
        let root = directory.join("root");
        let home = directory.join("home");
        fs::create_dir(&home).expect("home");
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("home mode");
        let repository = create_repository(directory, key);
        let workspace = unique_name("agent-selection");
        // An untrusted container environment must not select a host endpoint.
        let config_path = repository.join(".devcontainer/devcontainer.json");
        let mut config: serde_json::Value =
            serde_json::from_slice(&fs::read(&config_path).expect("config")).expect("config JSON");
        config["containerEnv"] = serde_json::json!({"SSH_AUTH_SOCK": automatic});
        configure(&repository, &workspace, &mut config);
        fs::write(
            &config_path,
            serde_json::to_vec(&config).expect("config JSON"),
        )
        .expect("config");
        require_success(
            &Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(["add", ".devcontainer"])
                .output()
                .expect("stage fixture"),
            "stage fixture configuration",
        );
        require_success(
            &Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(["commit", "-m", "workspace credential fixture"])
                .output()
                .expect("commit"),
            "commit container environment",
        );
        let checkout = root
            .join("workspaces")
            .join(&workspace)
            .join("checkout")
            .join(&workspace);
        let workflow = Self {
            binary,
            root,
            home,
            workspace,
            checkout,
        };
        require_success(
            &workflow.invoke(
                &[
                    "credentials",
                    "enable",
                    &workflow.workspace,
                    "ssh-agent",
                    "--socket",
                    selected.to_str().expect("selector"),
                ],
                automatic,
            ),
            "select agent",
        );
        if let Some(origin) = origin {
            require_success(
                &workflow.invoke(
                    &[
                        "credentials",
                        "enable",
                        &workflow.workspace,
                        "git-https",
                        "--host",
                        origin,
                    ],
                    automatic,
                ),
                "stage HTTPS origin",
            );
        }
        require_success(
            &workflow.invoke(
                &[
                    "--no-modify-ssh-config",
                    "create",
                    repository.to_str().expect("repository"),
                    "--name",
                    &workflow.workspace,
                ],
                automatic,
            ),
            "create agent workspace",
        );
        workflow
    }

    fn spawn(&self, arguments: &[&str], automatic: &Path) -> BoundedChild {
        let mut command = Command::new(&self.binary);
        // Keep Docker's plugin lookup on the same configuration as the suite's
        // prerequisite checks, even though cdenv uses an isolated home.
        if std::env::var_os("DOCKER_CONFIG").is_none_or(|path| path.is_empty())
            && let Some(home) = std::env::home_dir()
        {
            command.env("DOCKER_CONFIG", home.join(".docker"));
        }
        BoundedChild(Some(
            command
                .args(["--root", self.root.to_str().expect("root")])
                .args(arguments)
                .env("HOME", &self.home)
                .env("SSH_AUTH_SOCK", automatic)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start public command"),
        ))
    }

    fn invoke(&self, arguments: &[&str], automatic: &Path) -> Output {
        self.spawn(arguments, automatic)
            .finish(Duration::from_mins(2))
    }

    fn ssh(&self, script: &str, automatic: &Path) -> BoundedChild {
        self.spawn(
            &[
                "ssh",
                &self.workspace,
                "--",
                "/bin/sh",
                "-c",
                &remote_script(script),
            ],
            automatic,
        )
    }

    fn select(&self, selected: &Path, automatic: &Path) {
        require_success(
            &self.invoke(
                &[
                    "credentials",
                    "enable",
                    &self.workspace,
                    "ssh-agent",
                    "--socket",
                    selected.to_str().expect("selector"),
                ],
                automatic,
            ),
            "explicit agent reconciliation",
        );
    }

    fn assert_identity(&self, expected: &Path, automatic: &Path) {
        let output = self
            .ssh("ssh-add -L", automatic)
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
        require_success(&output, "selected agent identity");
        let expected = fs::read_to_string(expected).expect("public key");
        let output = String::from_utf8(output.stdout).expect("identity text");
        assert_eq!(
            output.lines().count(),
            1,
            "only the selected agent identity is exposed"
        );
        assert_eq!(
            output.split_whitespace().take(2).collect::<Vec<_>>(),
            expected.split_whitespace().take(2).collect::<Vec<_>>()
        );
    }

    fn recover(&self, automatic: &Path) {
        require_success(
            &self.invoke(&["up", &self.workspace], automatic),
            "credential bridge recovery",
        );
    }

    fn state(&self) -> serde_json::Value {
        let path = self
            .root
            .join("workspaces")
            .join(&self.workspace)
            .join("state.json");
        serde_json::from_slice(&fs::read(path).expect("workspace state")).expect("state JSON")
    }
}

impl Drop for AgentWorkflow {
    fn drop(&mut self) {
        let _ = self
            .spawn(&["down", &self.workspace], Path::new("/nonexistent-agent"))
            .try_finish(Duration::from_mins(2));
    }
}

struct RollbackResources(String);

impl RollbackResources {
    fn spawn_docker(arguments: &[&str]) -> BoundedChild {
        BoundedChild(
            Command::new("docker")
                .args(arguments)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .ok(),
        )
    }

    fn docker(arguments: &[&str]) -> Output {
        Self::spawn_docker(arguments).finish(AGENT_PUBLIC_COMMAND_TIMEOUT)
    }

    fn workspace_containers(&self) -> BoundedChild {
        Self::spawn_docker(&[
            "ps",
            "-aq",
            "--no-trunc",
            "--filter",
            &format!("volume={}", self.0),
        ])
    }
}

impl Drop for RollbackResources {
    fn drop(&mut self) {
        let cleanup_timeout = Duration::from_secs(10);
        if let Some(containers) = self.workspace_containers().try_finish(cleanup_timeout)
            && containers.status.success()
        {
            for id in String::from_utf8_lossy(&containers.stdout).lines() {
                let _ = Self::spawn_docker(&["rm", "-f", id]).try_finish(cleanup_timeout);
            }
        }
        let _ = Self::spawn_docker(&["rm", "-f", &self.0]).try_finish(cleanup_timeout);
        let _ = Self::spawn_docker(&["volume", "rm", &self.0]).try_finish(cleanup_timeout);
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "keep the rollback assertions in transaction order"
)]
fn packaged_failed_rebuild_revokes_candidate_and_restores_old_credentials() {
    let shared = std::env::var_os("CDENV_INTEGRATION_SHARED_TMP")
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let temporary = tempfile::tempdir_in(shared).expect("rollback fixture directory");
    let agent = Agent::start(temporary.path());
    let resources = RollbackResources(unique_name("credential-rollback"));
    let docker = RollbackResources::docker;
    let workflow = AgentWorkflow::build(
        temporary.path(),
        &agent.public_key,
        &agent.socket,
        &agent.socket,
        None,
        |_, _, config| {
            config["mounts"] = serde_json::json!([format!(
                "source={},target=/rollback-data,type=volume",
                resources.0
            )]);
            config["onCreateCommand"] = serde_json::json!([
                "/bin/sh",
                "-ec",
                r#"
key=.devcontainer/fixture-agent-key.pub
timeout 10 ssh-add -T "$key"
if [ -f .rollback-fail ]; then
    test "$(cat /rollback-data/data)" = volume-data
    old=$(cat .rollback-old-socket)
    test "$SSH_AUTH_SOCK" != "$old"
    rc=0
    SSH_AUTH_SOCK="$old" timeout 10 ssh-add -T "$key" || rc=$?
    test "$rc" = 2
    printf '%s\n' "$SSH_AUTH_SOCK" > .rollback-candidate-socket
    exit 42
fi
printf '%s\n' "$SSH_AUTH_SOCK" > .rollback-old-socket
printf volume-data > /rollback-data/data
"#
            ]);
        },
    );
    let containers = resources
        .workspace_containers()
        .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    require_success(&containers, "find original container");
    let original = String::from_utf8(containers.stdout).expect("original container ID");
    assert_eq!(original.lines().count(), 1);
    let original = original.trim();
    let before = workflow.state();
    assert_eq!(before["active"]["containerId"], original);
    workflow.assert_identity(&agent.public_key, &agent.socket);
    require_success(
        &docker(&[
            "run",
            "-d",
            "--name",
            &resources.0,
            "buildpack-deps:trixie",
            "sleep",
            "infinity",
        ]),
        "start unrelated container",
    );
    let unrelated = || {
        docker(&[
            "inspect",
            "--format",
            "{{.Id}} {{.State.Running}} {{.State.StartedAt}}",
            &resources.0,
        ])
    };
    let unrelated_before = unrelated();
    require_success(
        &unrelated_before,
        "inspect unrelated container before rebuild",
    );
    fs::write(workflow.checkout.join(".rollback-dirty"), b"checkout-data").expect("dirty checkout");
    fs::write(workflow.checkout.join(".rollback-fail"), b"").expect("arm candidate hook failure");

    let rebuild = workflow.invoke(&["rebuild", &workflow.workspace], &agent.socket);
    let error = String::from_utf8_lossy(&rebuild.stderr);
    assert!(
        !rebuild.status.success(),
        "rebuild must report the hook failure"
    );
    let candidate = fs::read_to_string(workflow.checkout.join(".rollback-candidate-socket"))
        .unwrap_or_else(|err| {
            panic!("candidate never signed and rejected the old endpoint: {err}; {error}")
        });
    assert!(
        error.contains("replacement failed during BackupRenamed"),
        "{error}"
    );
    let after = workflow.state();
    assert_eq!(after["operation"]["kind"], "idle", "{after}");
    assert_eq!(
        after["active"]["generation"],
        before["active"]["generation"]
    );
    assert_eq!(after["active"]["containerId"], original);
    let containers = resources
        .workspace_containers()
        .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    require_success(&containers, "find retained containers");
    assert_eq!(String::from_utf8_lossy(&containers.stdout).trim(), original);

    // Probe before a public SSH attach can recreate a missing supervisor.
    let old =
        fs::read_to_string(workflow.checkout.join(".rollback-old-socket")).expect("old socket");
    require_success(
        &docker(&[
            "exec",
            "-w",
            "/workspaces/credential-release-gate",
            "-e",
            &format!("SSH_AUTH_SOCK={}", old.trim()),
            "-e",
            &format!("CANDIDATE_SOCKET={}", candidate.trim()),
            original,
            "/bin/sh",
            "-ec",
            r#"
key=.devcontainer/fixture-agent-key.pub
timeout 10 ssh-add -T "$key"
rc=0
SSH_AUTH_SOCK="$CANDIDATE_SOCKET" timeout 10 ssh-add -T "$key" || rc=$?
test "$rc" = 2
test "$(cat /rollback-data/data)" = volume-data
test "$(cat .rollback-dirty)" = checkout-data
"#,
        ]),
        "verify restored credentials, candidate denial, named-volume data and dirty checkout",
    );
    let unrelated_after = unrelated();
    require_success(
        &unrelated_after,
        "inspect unrelated container after rebuild",
    );
    assert_eq!(unrelated_after.stdout, unrelated_before.stdout);
}

struct ComposeCredentialResources {
    name: String,
    workspace: Option<String>,
}

impl Drop for ComposeCredentialResources {
    fn drop(&mut self) {
        let docker = RollbackResources::spawn_docker;
        let limit = Duration::from_secs(10);
        if let Some(containers) = docker(&[
            "ps",
            "-aq",
            "--no-trunc",
            "--filter",
            &format!("label=cdenv.test.fixture={}", self.name),
        ])
        .try_finish(limit)
            && containers.status.success()
        {
            for id in String::from_utf8_lossy(&containers.stdout).lines() {
                let _ = docker(&["rm", "-f", id]).try_finish(limit);
            }
        }
        let _ = docker(&["network", "rm", &self.name]).try_finish(limit);
        let _ = docker(&["volume", "rm", &self.name]).try_finish(limit);
        if let Some(workspace) = &self.workspace {
            for generation in [1, 2] {
                let tag = format!("cdenv/{workspace}-compose-base:{generation}");
                let _ = docker(&["image", "rm", &tag]).try_finish(limit);
            }
        }
    }
}

fn docker_text(arguments: &[&str], operation: &str) -> String {
    let output = RollbackResources::docker(arguments);
    require_success(&output, operation);
    String::from_utf8(output.stdout)
        .expect("Docker text output")
        .trim()
        .to_owned()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "keep the partial replacement and credential assertions in transaction order"
)]
fn packaged_compose_partial_replacement_isolates_credentials_until_explicit_recovery() {
    let shared = std::env::var_os("CDENV_INTEGRATION_SHARED_TMP")
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let temporary = tempfile::tempdir_in(shared).expect("Compose credential fixture directory");
    let agent = Agent::start(temporary.path());
    let socket = temporary.path().join("confirmation.sock");
    let policy = temporary.path().join("confirmation-policy");
    let pending = temporary.path().join("confirmation-pending");
    fs::write(&policy, "allow").expect("allow policy");
    let _confirmation = BoundedChild(Some(
        Command::new(env!("CARGO_BIN_EXE_credential-confirmation-agent"))
            .args([&socket, &agent.socket, &policy, &pending])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("simulated confirmation agent"),
    ));
    wait_for_path(&socket, "simulated confirmation agent");

    let mut resources = ComposeCredentialResources {
        name: unique_name("credential-compose"),
        workspace: None,
    };
    let compose_yaml = include_str!("../fixtures/credential-compose-partial/compose.yaml")
        .replace("FIXTURE_NAME", &resources.name);
    let workflow = AgentWorkflow::build(
        temporary.path(),
        &agent.public_key,
        &socket,
        &agent.socket,
        None,
        |repository, workspace, config| {
            resources.workspace = Some(workspace.to_owned());
            fs::write(repository.join(".devcontainer/compose.yaml"), &compose_yaml)
                .expect("Compose fixture");
            *config = serde_json::json!({
                "dockerComposeFile": "compose.yaml",
                "service": "primary",
                "runServices": ["primary", "worker"],
                "workspaceFolder": "/workspaces/credential-release-gate"
            });
        },
    );
    let before = workflow.state();
    let project = before["active"]["scenario"]["project"]
        .as_str()
        .expect("recorded Compose project");
    assert_eq!(
        before["active"]["scenario"]["managedServices"],
        serde_json::json!(["primary", "worker"])
    );
    let service_id = |service: &str| {
        let id = docker_text(
            &[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                &format!("label=com.docker.compose.project={project}"),
                "--filter",
                &format!("label=com.docker.compose.service={service}"),
            ],
            "find exact Compose service",
        );
        assert_eq!(id.len(), 64, "expected one full ID for {service}: {id:?}");
        id
    };
    let original = service_id("primary");
    let original_worker = service_id("worker");
    let docker = RollbackResources::docker;
    let compose_file = workflow.checkout.join(".devcontainer/compose.yaml");
    require_success(
        &docker(&[
            "compose",
            "--project-directory",
            workflow.checkout.to_str().expect("checkout path"),
            "--project-name",
            project,
            "--file",
            compose_file.to_str().expect("Compose file path"),
            "up",
            "--detach",
            "--no-deps",
            "observer",
        ]),
        "start unmanaged service in the same Compose project",
    );
    require_success(
        &docker(&[
            "run",
            "-d",
            "--label",
            &format!("cdenv.test.fixture={}", resources.name),
            "--name",
            &resources.name,
            "buildpack-deps:trixie",
            "sleep",
            "infinity",
        ]),
        "start unrelated container",
    );
    let inspect_running = |container: &str| {
        docker_text(
            &[
                "inspect",
                "--format",
                "{{.Id}} {{.State.Running}} {{.State.StartedAt}}",
                container,
            ],
            "inspect container identity and start time",
        )
    };
    let observer = service_id("observer");
    let unaffected = || (inspect_running(&observer), inspect_running(&resources.name));
    let unaffected_before = unaffected();
    assert!(unaffected_before.0.contains(" true "));
    assert!(unaffected_before.1.contains(" true "));
    let verify_primary = |id: &str, state: &serde_json::Value, generation: u64| {
        let actual = docker_text(
            &[
                "container",
                "inspect",
                "--format",
                concat!(
                    "{{.Id}} {{.Image}} {{.State.Running}} ",
                    "{{index .Config.Labels \"cdenv.installation\"}} ",
                    "{{index .Config.Labels \"cdenv.workspace\"}} ",
                    "{{index .Config.Labels \"cdenv.generation\"}}"
                ),
                id,
            ],
            "inspect the primary independently through Docker",
        );
        assert_eq!(state["active"]["containerId"], id);
        assert_eq!(state["active"]["generation"], generation);
        assert_eq!(
            actual,
            format!(
                "{id} {} true {} {} {generation}",
                state["active"]["imageId"].as_str().expect("image ID"),
                state["installationId"].as_str().expect("installation ID"),
                workflow.workspace
            )
        );
    };
    verify_primary(&original, &before, 1);
    assert_eq!(
        workflow.status(&agent.socket)["capabilities"]["ssh-agent"]["active"],
        true
    );
    let old = workflow
        .ssh(
            r#"timeout 10 ssh-add -T .devcontainer/fixture-agent-key.pub &&
               printf volume-data > /credential-data/data &&
               printf checkout-data > .credential-compose-dirty &&
               printf '%s\n' "$SSH_AUTH_SOCK""#,
            &agent.socket,
        )
        .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    require_success(&old, "original primary signs and writes fixture data");
    let old_socket = String::from_utf8(old.stdout).expect("old endpoint");
    let old_socket = old_socket.trim();
    assert!(old_socket.starts_with('/'));

    // Compose starts the primary before trying to start this dependent service.
    fs::write(
        &compose_file,
        compose_yaml.replace("/bin/sleep", "/missing-fixture-entrypoint"),
    )
    .expect("arm worker startup failure");
    fs::write(&policy, "timeout").expect("hold the original client's signature");
    let old_client = workflow.ssh(
        "ssh-add -T .devcontainer/fixture-agent-key.pub && touch .credential-compose-old-signed",
        &agent.socket,
    );
    wait_for_path(&pending, "original generation's pending signature");
    let rebuild = workflow.invoke(&["rebuild", &workflow.workspace], &agent.socket);
    assert!(
        !rebuild.status.success(),
        "expected partial rebuild; stdout: {}",
        String::from_utf8_lossy(&rebuild.stdout)
    );
    let interrupted = workflow.state();
    assert_eq!(interrupted["active"], before["active"]);
    let recovery = &interrupted["interruptedComposeRebuild"];
    assert_eq!(
        recovery["phase"],
        "recreation",
        "{interrupted}\n{}",
        String::from_utf8_lossy(&rebuild.stderr)
    );
    assert_eq!(recovery["generation"], 2);
    let candidate = service_id("primary");
    let worker = service_id("worker");
    assert_ne!(candidate, original);
    assert_ne!(worker, original_worker);
    assert_eq!(
        recovery["partial"]["services"]["primary"],
        serde_json::json!({
            "state": "present", "container": candidate, "running": true, "health": "healthy"
        })
    );
    assert_eq!(
        recovery["partial"]["services"]["worker"],
        serde_json::json!({
            "state": "present", "container": worker, "running": false, "health": "unknown"
        })
    );
    assert!(
        !old_client
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT)
            .status
            .success()
    );
    wait_for_path_removal(&pending, "original generation's signature cancellation");
    let (status, report) = workflow.status_report(&agent.socket);
    assert!(!status.status.success(), "{report}");
    assert_eq!(report["capabilities"]["ssh-agent"]["active"], false);
    assert_eq!(unaffected(), unaffected_before);

    fs::write(&compose_file, compose_yaml).expect("restore working sidecar");
    assert!(
        !workflow
            .invoke(&["up", &workflow.workspace], &agent.socket)
            .status
            .success(),
        "ordinary up must not adopt the uncommitted primary"
    );
    assert_eq!(workflow.state()["active"], before["active"]);
    assert_eq!(service_id("primary"), candidate);
    require_success(
        &docker(&[
            "exec",
            "-w",
            "/workspaces/credential-release-gate",
            "-e",
            &format!("SSH_AUTH_SOCK={old_socket}"),
            &candidate,
            "/bin/sh",
            "-ec",
            r#"
test ! -e "$HOME/.cdenv/credentials"
rc=0
timeout 10 ssh-add -T .devcontainer/fixture-agent-key.pub || rc=$?
test "$rc" = 2
test "$(cat /credential-data/data)" = volume-data
test "$(cat .credential-compose-dirty)" = checkout-data
"#,
        ]),
        "failed primary cannot use the old endpoint; its checkout and volume are intact",
    );

    fs::write(&policy, "allow").expect("allow recovered signatures");
    require_success(
        &workflow.invoke(&["rebuild", &workflow.workspace], &agent.socket),
        "explicit Compose recovery",
    );
    let recovered = workflow.state();
    let primary = service_id("primary");
    assert_ne!(primary, original);
    assert_ne!(primary, candidate);
    assert_eq!(recovered["operation"]["kind"], "idle");
    assert!(recovered["interruptedComposeRebuild"].is_null());
    verify_primary(&primary, &recovered, 2);
    for replaced in [&original, &candidate, &worker] {
        assert!(!docker(&["container", "inspect", replaced]).status.success());
    }
    assert!(inspect_running(&service_id("worker")).contains(" true "));
    assert_eq!(
        workflow.status(&agent.socket)["capabilities"]["ssh-agent"]["active"],
        true
    );
    require_success(
        &workflow
            .ssh(
                &format!(
                    r#"
set -e
test "$SSH_AUTH_SOCK" != '{old_socket}'
timeout 10 ssh-add -T .devcontainer/fixture-agent-key.pub
rc=0
SSH_AUTH_SOCK='{old_socket}' timeout 10 ssh-add -T .devcontainer/fixture-agent-key.pub || rc=$?
test "$rc" = 2
test "$(cat /credential-data/data)" = volume-data
test "$(cat .credential-compose-dirty)" = checkout-data
test ! -e .credential-compose-old-signed
"#
                ),
                &agent.socket,
            )
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "only the recovered primary signs; old replies and endpoints stay isolated",
    );
    assert_eq!(unaffected(), unaffected_before);
}

#[test]
fn packaged_ssh_agent_explicit_auto_selection_refresh_and_container_socket_isolation() {
    let shared = std::env::var_os("CDENV_INTEGRATION_SHARED_TMP")
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let temporary = tempfile::Builder::new()
        .prefix("cdenv-selection-")
        .tempdir_in(shared)
        .expect("temporary");
    let second_root = temporary.path().join("second");
    fs::create_dir(&second_root).expect("second agent directory");
    let mut first = Agent::start(temporary.path());
    let second = Agent::start(&second_root);
    let workflow = AgentWorkflow::create(
        temporary.path(),
        &first.public_key,
        &first.socket,
        &second.socket,
    );
    workflow.assert_identity(&first.public_key, &second.socket);

    // A container-provided host pathname is not a host endpoint selector.
    let attack = workflow
        .ssh(
            &format!("SSH_AUTH_SOCK='{}' ssh-add -L", second.socket.display()),
            &second.socket,
        )
        .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    assert!(
        !attack.status.success(),
        "container path reached a host endpoint"
    );
    workflow.assert_identity(&first.public_key, &second.socket);

    let _ = first.child.kill();
    let _ = first.child.wait();
    // Reconciliation retains the unavailable explicit selector, even with a
    // healthy different agent in the invoking host environment.
    workflow.select(&first.socket, &second.socket);
    let unavailable = workflow
        .ssh("ssh-add -L", &second.socket)
        .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    assert!(
        !unavailable.status.success(),
        "explicit selector fell back to automatic agent"
    );
    first.restart_same_path();
    workflow.assert_identity(&first.public_key, &second.socket);

    workflow.select(Path::new("auto"), &first.socket);
    workflow.assert_identity(&first.public_key, &first.socket);
    // Read/use commands with a different host environment cannot mutate auto.
    workflow.assert_identity(&first.public_key, &second.socket);
    workflow.select(Path::new("auto"), &second.socket);
    workflow.assert_identity(&second.public_key, &second.socket);
    workflow.select(Path::new("auto"), &first.socket);
    workflow.assert_identity(&first.public_key, &first.socket);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the ordered confirmation and concurrent-client scenario stays auditable"
)]
fn packaged_ssh_agent_simulated_confirmation_allow_reject_timeout_recovery_and_client_isolation() {
    let shared = std::env::var_os("CDENV_INTEGRATION_SHARED_TMP")
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let temporary = tempfile::Builder::new()
        .prefix("cdenv-confirmation-")
        .tempdir_in(shared)
        .expect("temporary");
    let agent = Agent::start(temporary.path());
    let socket = temporary.path().join("confirmation.sock");
    let policy = temporary.path().join("confirmation-policy");
    let pending = temporary.path().join("confirmation-pending");
    fs::write(&policy, "allow").expect("allow policy");
    let _confirmation = BoundedChild(Some(
        Command::new(env!("CARGO_BIN_EXE_credential-confirmation-agent"))
            .args([&socket, &agent.socket, &policy, &pending])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("simulated confirmation agent"),
    ));
    wait_for_path(&socket, "simulated confirmation agent");
    let workflow =
        AgentWorkflow::create(temporary.path(), &agent.public_key, &socket, &agent.socket);
    let sign = "printf confirmation-message > .confirmation-message; rm -f .confirmation-message.sig; ssh-keygen -Y sign -f .devcontainer/fixture-agent-key.pub -n cdenv .confirmation-message";
    require_success(
        &workflow
            .ssh(sign, &agent.socket)
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "simulated allowed signature",
    );
    let allowed = temporary.path().join("allowed-signers");
    fs::write(
        &allowed,
        format!(
            "fixture {}",
            fs::read_to_string(&agent.public_key).expect("key")
        ),
    )
    .expect("allowed signers");
    let message = fs::File::open(workflow.checkout.join(".confirmation-message")).expect("message");
    require_success(
        &Command::new("ssh-keygen")
            .args(["-Y", "verify", "-f"])
            .arg(&allowed)
            .args(["-I", "fixture", "-n", "cdenv", "-s"])
            .arg(workflow.checkout.join(".confirmation-message.sig"))
            .stdin(message)
            .output()
            .expect("verify"),
        "real signature from simulated allow policy",
    );

    fs::write(&policy, "reject").expect("reject policy");
    let rejected = workflow
        .ssh(sign, &agent.socket)
        .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    assert!(
        !rejected.status.success(),
        "simulated rejected signing succeeded"
    );
    assert!(!workflow.checkout.join(".confirmation-message.sig").exists());
    workflow.assert_identity(&agent.public_key, &agent.socket);

    // Hold an unrelated public SSH session across both pending confirmation and
    // timeout. A second signing client must also succeed while the first waits.
    let mut unrelated = workflow.ssh("touch .confirmation-client-ready; while [ ! -f .confirmation-client-release ]; do sleep 0.1; done; printf survived", &agent.socket);
    wait_for_path(
        &workflow.checkout.join(".confirmation-client-ready"),
        "unrelated client",
    );
    fs::write(&policy, "timeout").expect("timeout policy");
    let start = Instant::now();
    let waiting = workflow.ssh(sign, &agent.socket);
    wait_for_path(&pending, "simulated pending confirmation");
    fs::write(&policy, "allow").expect("allow other clients");
    workflow.assert_identity(&agent.public_key, &agent.socket);
    // Use a separate message so concurrent clients cannot overwrite each
    // other's output artifacts.
    let other_sign = sign.replace(".confirmation-message", ".confirmation-other-message");
    require_success(
        &workflow
            .ssh(&other_sign, &agent.socket)
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "sign while confirmation pending",
    );
    let timeout = cdenv_core::credential_broker::BROKER_OPERATION_TIMEOUT;
    let timed_out = waiting.finish(timeout + Duration::from_secs(15));
    assert!(
        !timed_out.status.success(),
        "pending confirmation unexpectedly signed"
    );
    assert!(
        start.elapsed() >= timeout,
        "signing failed before the confirmation deadline"
    );
    assert!(
        start.elapsed() < timeout + Duration::from_secs(20),
        "confirmation timeout was not bounded"
    );
    assert!(!workflow.checkout.join(".confirmation-message.sig").exists());
    wait_for_path_removal(&pending, "simulated confirmation cancellation");
    assert!(
        unrelated
            .0
            .as_mut()
            .expect("child")
            .try_wait()
            .expect("unrelated client")
            .is_none(),
        "timeout stopped an unrelated client"
    );
    workflow.recover(&agent.socket);
    require_success(
        &workflow
            .ssh(sign, &agent.socket)
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "signing recovers after confirmation timeout",
    );
    fs::write(
        workflow.checkout.join(".confirmation-client-release"),
        b"release",
    )
    .expect("release client");
    let survived = unrelated.finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    require_success(&survived, "unrelated client survived confirmation timeout");
    assert_eq!(survived.stdout, b"survived");
}

const REVOCATION_ORIGIN: &str = "https://credential.test:9443";
const REVOCATION_CURRENT_TOKEN: &str = "credential-revocation-current-token";
// No HTTPS server is needed: `git credential fill` exercises only the managed
// helper, the broker, and the host helper chain for the granted origin.
const REVOCATION_LOOKUP: &str = "printf 'protocol=https\\nhost=credential.test:9443\\npath=team/repo.git\\n\\n' | GIT_TERMINAL_PROMPT=0 git credential fill";
// Bounded checkout-marker gates and atomic result records shared by the
// long-lived old-client scripts.
const REVOCATION_SHELL_PRELUDE: &str = "set -u; gate() { i=0; while [ ! -f \"$1\" ]; do i=$((i + 1)); [ \"$i\" -le 1200 ] || exit 40; sleep 0.05; done; }; record() { printf '%s' \"$2\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; };";

// A process killed through its group may linger as a zombie until reparented.
fn process_exited(pid: &str) -> bool {
    Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .is_ok_and(|output| {
            !output.status.success() || output.stdout.trim_ascii().starts_with(b"Z")
        })
}

// Resumes a deliberately stopped supervisor even when an assertion fails.
struct StoppedProcess(String);

impl StoppedProcess {
    fn stop(pid: String) -> Self {
        require_success(
            &Command::new("kill")
                .args(["-STOP", &pid])
                .output()
                .expect("stop process"),
            "stop supervisor",
        );
        Self(pid)
    }
}

impl Drop for StoppedProcess {
    fn drop(&mut self) {
        let _ = Command::new("kill").args(["-CONT", &self.0]).status();
    }
}

impl AgentWorkflow {
    fn supervisor_pid(&self) -> String {
        let state = self
            .root
            .join("workspaces")
            .join(&self.workspace)
            .join("runtime/supervisor.json");
        let supervisor: serde_json::Value =
            serde_json::from_slice(&fs::read(state).expect("supervisor state"))
                .expect("supervisor state JSON");
        supervisor["pid"]
            .as_u64()
            .expect("supervisor PID")
            .to_string()
    }

    fn restart_supervisor(&self, automatic: &Path) {
        require_success(
            &Command::new("kill")
                .args(["-KILL", &self.supervisor_pid()])
                .output()
                .expect("kill supervisor"),
            "controlled supervisor loss",
        );
        std::thread::sleep(Duration::from_millis(100));
        self.recover(automatic);
    }

    fn status(&self, automatic: &Path) -> serde_json::Value {
        let (status, report) = self.status_report(automatic);
        require_success(&status, "credential status");
        report
    }

    /// Status still reports durable grants as JSON when it exits nonzero
    /// because the live transport cannot be authenticated.
    fn status_report(&self, automatic: &Path) -> (Output, serde_json::Value) {
        let status = self
            .spawn(
                &["credentials", "status", &self.workspace, "--json"],
                automatic,
            )
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
        let report = serde_json::from_slice(&status.stdout).unwrap_or_else(|error| {
            panic!(
                "status JSON: {error}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&status.stdout),
                String::from_utf8_lossy(&status.stderr)
            )
        });
        (status, report)
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the synchronized revocation phases remain explicit and auditable"
)]
fn packaged_revocation_suppresses_pending_operations_and_denies_old_clients() {
    let shared = std::env::var_os("CDENV_INTEGRATION_SHARED_TMP")
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let temporary = tempfile::Builder::new()
        .prefix("cdenv-revocation-")
        .tempdir_in(shared)
        .expect("temporary");
    let agent = Agent::start(temporary.path());
    let socket = temporary.path().join("confirmation.sock");
    let policy = temporary.path().join("confirmation-policy");
    let pending = temporary.path().join("confirmation-pending");
    fs::write(&policy, "allow").expect("allow policy");
    let _confirmation = BoundedChild(Some(
        Command::new(env!("CARGO_BIN_EXE_credential-confirmation-agent"))
            .args([&socket, &agent.socket, &policy, &pending])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("simulated confirmation agent"),
    ));
    wait_for_path(&socket, "simulated confirmation agent");
    let workflow = AgentWorkflow::revocable(
        temporary.path(),
        &agent.public_key,
        &socket,
        &agent.socket,
        REVOCATION_ORIGIN,
    );

    // The host helper records every invocation. In blocking mode it announces
    // its PID, then holds its response until the test releases it.
    let pending_token = format!("{SECRET_MARKER}-revoked-pending-https");
    let helper_directory = temporary.path().join("helper");
    fs::create_dir(&helper_directory).expect("helper directory");
    let invocations = helper_directory.join("invocations");
    let block = helper_directory.join("block");
    let started = helper_directory.join("started");
    let release = helper_directory.join("release");
    let completed = helper_directory.join("completed");
    let helper = temporary.path().join("blocking-helper");
    fs::write(
        &helper,
        format!(
            "#!/bin/sh\n[ \"$1\" = get ] || exit 0\ncat >/dev/null\nd='{directory}'\nprintf '%s\\n' \"$$\" >> \"$d/invocations\"\nif [ -f \"$d/block\" ]; then\n  printf '%s' \"$$\" > \"$d/started.tmp\" && mv \"$d/started.tmp\" \"$d/started\"\n  i=0\n  while [ ! -f \"$d/release\" ]; do i=$((i + 1)); [ \"$i\" -le 1200 ] || exit 1; sleep 0.05; done\n  printf 'username=alice\\npassword=%s\\n' '{pending_token}'\n  : > \"$d/completed\"\n  exit 0\nfi\nprintf 'username=alice\\npassword=%s\\n' '{REVOCATION_CURRENT_TOKEN}'\n",
            directory = helper_directory.display(),
        ),
    )
    .expect("host helper");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).expect("helper mode");
    fs::write(
        workflow.home.join(".gitconfig"),
        format!("[credential]\n\thelper = !{}\n", helper.display()),
    )
    .expect("host Git config");
    let helper_invocations =
        || fs::read_to_string(&invocations).map_or(0, |value| value.lines().count());
    let checkout = workflow.checkout.clone();
    let read_record = |name: &str| {
        let path = checkout.join(name);
        wait_for_path(&path, name);
        fs::read_to_string(path).expect("phase record")
    };
    let current_lookup =
        format!("{REVOCATION_LOOKUP} | grep -qx 'password={REVOCATION_CURRENT_TOKEN}'");
    require_success(
        &workflow
            .ssh(&current_lookup, &agent.socket)
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "baseline host-helper HTTPS lookup",
    );
    assert_eq!(helper_invocations(), 1);

    // One old client retains its session environment across every phase.
    fs::write(&block, b"block").expect("blocking helper mode");
    let old_script = format!(
        "{REVOCATION_SHELL_PRELUDE} test -S \"$SSH_AUTH_SOCK\" || exit 20; \
         record .revocation-old-socket \"$SSH_AUTH_SOCK\"; touch .revocation-ready; \
         {REVOCATION_LOOKUP} > .revocation-pending-output 2>&1; record .revocation-pending-status \"$?\"; \
         gate .revocation-go-sign; printf revocation > .revocation-message; rm -f .revocation-message.sig; \
         ssh-keygen -Y sign -f .devcontainer/fixture-agent-key.pub -n cdenv .revocation-message >/dev/null 2>&1; \
         record .revocation-sign-status \"$?\"; \
         gate .revocation-go-retained; ssh-add -L >/dev/null 2>&1; record .revocation-retained-agent-status \"$?\"; \
         {current_lookup}; record .revocation-retained-https-status \"$?\"; \
         printf phases-complete"
    );
    let old = workflow.ssh(&old_script, &agent.socket);
    wait_for_path(&checkout.join(".revocation-ready"), "old client readiness");

    // Phase 1: deny the origin while the host helper demonstrably holds the lookup.
    wait_for_path(&started, "pending host-helper lookup");
    let helper_pid = fs::read_to_string(&started).expect("helper PID");
    assert!(
        !checkout.join(".revocation-pending-status").exists(),
        "lookup completed before the helper was released"
    );
    require_success(
        &workflow.invoke(
            &[
                "credentials",
                "deny",
                &workflow.workspace,
                "git-https",
                REVOCATION_ORIGIN,
            ],
            &agent.socket,
        ),
        "deny origin during pending lookup",
    );
    assert_ne!(
        read_record(".revocation-pending-status"),
        "0",
        "revoked pending lookup returned a credential"
    );
    let pending_output = fs::read(checkout.join(".revocation-pending-output")).expect("output");
    assert!(
        !pending_output
            .windows(b"password=".len())
            .any(|value| value == b"password="),
        "revoked pending lookup delivered a password"
    );
    // Dropping the revoked lookup kills the helper's owned process group, so
    // releasing it afterward cannot produce a late response.
    for _ in 0..200 {
        if process_exited(helper_pid.trim()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        process_exited(helper_pid.trim()),
        "revocation did not cancel the pending host helper"
    );
    fs::write(&release, b"release").expect("release helper");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!completed.exists(), "cancelled host helper completed");
    assert!(!contains_bytes(&workflow.root, pending_token.as_bytes()));
    // The SSH-agent capability is unaffected by an HTTPS origin revocation.
    workflow.assert_identity(&agent.public_key, &agent.socket);

    // Phase 2: restore HTTPS, then disable only SSH-agent during a held signature.
    fs::remove_file(&block).expect("non-blocking helper mode");
    require_success(
        &workflow.invoke(
            &[
                "credentials",
                "allow",
                &workflow.workspace,
                "git-https",
                REVOCATION_ORIGIN,
            ],
            &agent.socket,
        ),
        "re-allow origin",
    );
    fs::write(&policy, "timeout").expect("timeout policy");
    fs::write(checkout.join(".revocation-go-sign"), b"go").expect("start signing");
    wait_for_path(&pending, "pending agent signature");
    let start = Instant::now();
    require_success(
        &workflow
            .spawn(
                &["credentials", "disable", &workflow.workspace, "ssh-agent"],
                &agent.socket,
            )
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "selective SSH-agent revocation during pending signature",
    );
    assert_ne!(
        read_record(".revocation-sign-status"),
        "0",
        "pending signature succeeded after revocation"
    );
    let prompt = cdenv_core::credential_broker::BROKER_OPERATION_TIMEOUT / 2;
    assert!(
        start.elapsed() < prompt,
        "revocation did not promptly close the pending agent stream"
    );
    assert!(!checkout.join(".revocation-message.sig").exists());
    wait_for_path_removal(&pending, "host closure of the revoked agent stream");
    // A regression past this point could sign rather than hang.
    fs::write(&policy, "allow").expect("allow policy");

    // Phase 3: the old client's retained endpoint is dead; other work is not.
    fs::write(checkout.join(".revocation-go-retained"), b"go").expect("retained checks");
    let old_output = old.finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    require_success(&old_output, "old client survives selective revocation");
    assert_eq!(old_output.stdout, b"phases-complete");
    assert_ne!(
        read_record(".revocation-retained-agent-status"),
        "0",
        "retained agent endpoint still served identities"
    );
    assert_eq!(
        read_record(".revocation-retained-https-status"),
        "0",
        "SSH-agent revocation disturbed retained HTTPS access"
    );
    require_success(
        &workflow
            .ssh(
                &format!(
                    "test -z \"${{SSH_AUTH_SOCK+x}}\" && {current_lookup} && printf unrelated"
                ),
                &agent.socket,
            )
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "unrelated new SSH session after selective revocation",
    );

    // Phase 4: supervisor loss and explicit recovery restore only persisted grants.
    workflow.restart_supervisor(&agent.socket);
    let old_socket =
        fs::read_to_string(checkout.join(".revocation-old-socket")).expect("retained socket path");
    let invoked = helper_invocations();
    let restarted = workflow
        .ssh(
            &format!(
                "test -z \"${{SSH_AUTH_SOCK+x}}\" || exit 21; if SSH_AUTH_SOCK='{old_socket}' ssh-add -L >/dev/null 2>&1; then exit 22; fi; {current_lookup} || exit 23; printf restarted"
            ),
            &agent.socket,
        )
        .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    require_success(&restarted, "recovery without revoked SSH-agent authority");
    assert_eq!(restarted.stdout, b"restarted");
    assert_eq!(helper_invocations(), invoked + 1);
    let status = workflow.status(&agent.socket);
    assert!(status["grants"]["sshAgent"].is_null());
    assert_eq!(status["capabilities"]["ssh-agent"]["configured"], false);
    assert_eq!(
        status["grants"]["gitHttps"],
        serde_json::json!([REVOCATION_ORIGIN])
    );

    // Phase 5: an unacknowledged revocation is durable but reports failure.
    // HTTPS stays granted, so its positive use after the retry proves the live
    // transport survived and a broken transport cannot pass for revocation.
    workflow.select(&socket, &agent.socket);
    workflow.assert_identity(&agent.public_key, &agent.socket);
    let retained = workflow.ssh(
        &format!(
            "{REVOCATION_SHELL_PRELUDE} test -S \"$SSH_AUTH_SOCK\" || exit 20; \
             touch .revocation-second-ready; gate .revocation-go-second; \
             ssh-add -L >/dev/null 2>&1; record .revocation-second-agent-status \"$?\"; \
             {current_lookup}; record .revocation-second-https-status \"$?\"; \
             printf retained"
        ),
        &agent.socket,
    );
    wait_for_path(
        &checkout.join(".revocation-second-ready"),
        "retained agent client readiness",
    );
    let stopped = StoppedProcess::stop(workflow.supervisor_pid());
    let unconfirmed = workflow
        .spawn(
            &["credentials", "disable", &workflow.workspace, "ssh-agent"],
            &agent.socket,
        )
        .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    assert!(
        !unconfirmed.status.success(),
        "unacknowledged revocation reported success"
    );
    assert!(
        String::from_utf8_lossy(&unconfirmed.stderr)
            .contains("permission revoked on disk, but live revocation is unconfirmed"),
        "unexpected unconfirmed revocation guidance: {}",
        String::from_utf8_lossy(&unconfirmed.stderr)
    );
    // The stopped supervisor cannot authenticate, so status fails closed
    // while still reporting the durable revocation.
    let (output, status) = workflow.status_report(&agent.socket);
    assert!(
        !output.status.success(),
        "status reported success while the supervisor could not be authenticated"
    );
    assert_eq!(status["transport"], "unavailable");
    assert!(status["grants"]["sshAgent"].is_null());
    assert_eq!(status["capabilities"]["ssh-agent"]["configured"], false);
    assert_eq!(
        status["grants"]["gitHttps"],
        serde_json::json!([REVOCATION_ORIGIN])
    );
    drop(stopped);
    // Disable always reconciles the live generation, even when the durable
    // grants are already revoked, so a retry can confirm live revocation.
    require_success(
        &workflow
            .spawn(
                &["credentials", "disable", &workflow.workspace, "ssh-agent"],
                &agent.socket,
            )
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "repeated disable confirms live revocation",
    );
    fs::write(checkout.join(".revocation-go-second"), b"go").expect("retained checks");
    let retained = retained.finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    require_success(&retained, "retained client after confirmed revocation");
    assert_eq!(retained.stdout, b"retained");
    assert_ne!(
        read_record(".revocation-second-agent-status"),
        "0",
        "retained agent endpoint served identities after confirmed revocation"
    );
    assert_eq!(
        read_record(".revocation-second-https-status"),
        "0",
        "retained HTTPS access failed after an unrelated revocation retry"
    );
    require_success(
        &workflow
            .ssh(
                &format!("test -z \"${{SSH_AUTH_SOCK+x}}\" && {current_lookup}"),
                &agent.socket,
            )
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "live transport after confirmed revocation retry",
    );

    // Phase 6: a denied origin stays denied across supervisor loss and
    // recovery. While the generation lives, its managed helper still routes the
    // origin to the broker, which refuses it; the recovered bridge omits the
    // origin, so the container's own Git configuration applies again.
    let native_helper = checkout.join(".revocation-native-helper");
    fs::write(
        &native_helper,
        "#!/bin/sh\n[ \"$1\" = get ] || exit 0\ncat >/dev/null\nprintf 'username=native\\npassword=native-container-token\\n'\n",
    )
    .expect("container-native helper");
    fs::set_permissions(&native_helper, fs::Permissions::from_mode(0o755))
        .expect("native helper mode");
    require_success(
        &workflow.invoke(
            &[
                "credentials",
                "deny",
                &workflow.workspace,
                "git-https",
                REVOCATION_ORIGIN,
            ],
            &agent.socket,
        ),
        "deny origin before supervisor loss",
    );
    let invoked = helper_invocations();
    let denied_lookup = format!(
        "if {REVOCATION_LOOKUP} > .revocation-denied-output 2>&1; then exit 31; fi; \
         if grep -q '^password=' .revocation-denied-output; then exit 32; fi"
    );
    require_success(
        &workflow
            .ssh(&denied_lookup, &agent.socket)
            .finish(AGENT_PUBLIC_COMMAND_TIMEOUT),
        "live denied origin returns no credential",
    );
    workflow.restart_supervisor(&agent.socket);
    let recovered = workflow
        .ssh(
            &format!(
                "{denied_lookup}; \
                 printf '[credential]\\n\\thelper = !%s/.revocation-native-helper\\n' \"$PWD\" > .revocation-native.gitconfig; \
                 export GIT_CONFIG_GLOBAL=\"$PWD/.revocation-native.gitconfig\"; \
                 {REVOCATION_LOOKUP} | grep -qx 'password=native-container-token' || exit 33; \
                 printf recovered"
            ),
            &agent.socket,
        )
        .finish(AGENT_PUBLIC_COMMAND_TIMEOUT);
    require_success(&recovered, "denied origin after supervisor recovery");
    assert_eq!(recovered.stdout, b"recovered");
    assert_eq!(
        helper_invocations(),
        invoked,
        "denied origin reached the host helper"
    );
    let status = workflow.status(&agent.socket);
    assert_eq!(status["grants"]["gitHttps"], serde_json::json!([]));
    assert!(status["grants"]["sshAgent"].is_null());
    assert_eq!(status["transport"], "healthy");
    assert!(!contains_bytes(&workflow.root, pending_token.as_bytes()));
    assert!(!contains_marker(&workflow.root));
}

const ACTIVE_LIFECYCLE_SCRIPT: &str = "test -S \"$SSH_AUTH_SOCK\" || exit 20; trap 'printf stopped >> .active-stops; exit 0' TERM; printf x >> .active-starts; touch .active-ready; while :; do sleep 1; done";

struct LifecycleWorkflow {
    agent: Agent,
    binary: PathBuf,
    root: PathBuf,
    home: PathBuf,
    workspace: String,
    checkout: PathBuf,
    _temporary: tempfile::TempDir,
}

impl LifecycleWorkflow {
    fn create() -> Self {
        Self::with_one_time(None)
    }

    fn with_one_time(hooks: Option<(&str, &str)>) -> Self {
        let binary = PathBuf::from(
            std::env::var_os("CDENV_CREDENTIAL_TEST_BINARY")
                .expect("xtask must provide the packaged cdenv binary"),
        );
        require_success(
            &run(&binary, &["__validate-artifacts"], &[]),
            "artifact validation",
        );
        let shared = std::env::var_os("CDENV_INTEGRATION_SHARED_TMP")
            .map_or_else(std::env::temp_dir, PathBuf::from);
        let temporary = tempfile::Builder::new()
            .prefix("cdenv-lifecycle-")
            .tempdir_in(shared)
            .expect("temporary workflow");
        let root = temporary.path().join("root");
        let home = temporary.path().join("home");
        fs::create_dir(&home).expect("home");
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("home mode");
        let agent = Agent::start(temporary.path());
        let repository = create_repository(temporary.path(), &agent.public_key);
        let config_path = repository.join(".devcontainer/devcontainer.json");
        let mut config: serde_json::Value =
            serde_json::from_slice(&fs::read(&config_path).expect("config")).expect("JSON");
        config["postStartCommand"] = serde_json::json!(["/bin/sh", "-c", ACTIVE_LIFECYCLE_SCRIPT]);
        if let Some((update, create)) = hooks {
            config["waitFor"] = serde_json::json!("onCreateCommand");
            config["updateContentCommand"] = serde_json::json!(["/bin/sh", "-c", update]);
            config["postCreateCommand"] = serde_json::json!(["/bin/sh", "-c", create]);
        }
        fs::write(
            &config_path,
            serde_json::to_vec(&config).expect("config JSON"),
        )
        .expect("config update");
        require_success(
            &Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(["commit", "-am", "active lifecycle fixture"])
                .output()
                .expect("commit"),
            "fixture commit",
        );
        let workspace = unique_name("lifecycle");
        let checkout = root
            .join("workspaces")
            .join(&workspace)
            .join("checkout")
            .join(&workspace);
        let workflow = Self {
            agent,
            binary,
            root,
            home,
            workspace,
            checkout,
            _temporary: temporary,
        };
        require_success(
            &workflow.invoke(&[
                "credentials",
                "enable",
                &workflow.workspace,
                "ssh-agent",
                "--socket",
                workflow.agent.socket.to_str().expect("socket"),
            ]),
            "enable credentials",
        );
        require_success(
            &workflow.invoke(&[
                "--no-modify-ssh-config",
                "create",
                repository.to_str().expect("repository"),
                "--name",
                &workflow.workspace,
            ]),
            "create active lifecycle",
        );
        if hooks.is_some() {
            wait_for_path(
                &workflow.checkout.join(".once-ready"),
                "one-time hook boundary",
            );
        } else {
            workflow.wait_for_hook();
        }
        workflow
    }

    fn invoke(&self, arguments: &[&str]) -> Output {
        let mut args = vec!["--root", self.root.to_str().expect("root")];
        args.extend_from_slice(arguments);
        run(
            &self.binary,
            &args,
            &[
                ("HOME", self.home.as_path()),
                ("SSH_AUTH_SOCK", self.agent.socket.as_path()),
            ],
        )
    }

    fn command(&self, command: &str) -> Output {
        self.invoke(&[command, &self.workspace])
    }

    fn workspace_root(&self) -> PathBuf {
        self.root.join("workspaces").join(&self.workspace)
    }

    fn record(&self) -> serde_json::Value {
        serde_json::from_slice(
            &fs::read(self.workspace_root().join("runtime/lifecycle-exec.json"))
                .expect("execution record"),
        )
        .expect("record JSON")
    }

    fn wait_for_hook(&self) {
        wait_for_path(&self.checkout.join(".active-ready"), "active hook");
    }

    fn clear_hook_readiness(&self) {
        fs::remove_file(self.checkout.join(".active-ready")).expect("clear readiness");
    }

    fn container_exec(&self, record: &serde_json::Value, arguments: &[&str]) -> Output {
        assert_eq!(
            record["identity"]["workspace"].as_str(),
            Some(self.workspace.as_str())
        );
        let user = format!("{}:{}", record["request"]["uid"], record["request"]["gid"]);
        let mut args = vec![
            "exec",
            "--user",
            &user,
            record["identity"]["container"].as_str().expect("container"),
        ];
        args.extend_from_slice(arguments);
        run(Path::new("docker"), &args, &[])
    }

    fn checkpoint(&self, record: &serde_json::Value) -> serde_json::Value {
        let path = format!(
            "{}/.cdenv-run-{}.json",
            record["request"]["stateDirectory"]
                .as_str()
                .expect("state directory"),
            record["request"]["ownership"]["execution"]
                .as_str()
                .expect("execution")
        );
        let output = self.container_exec(record, &["cat", &path]);
        require_success(&output, "read owned checkpoint");
        let state: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("checkpoint JSON");
        assert_eq!(state["plan"], record["request"]);
        state
    }

    fn cancel_owned(&self, record: &serde_json::Value, timeout: &str) -> serde_json::Value {
        let workspace_state: serde_json::Value = serde_json::from_slice(
            &fs::read(self.workspace_root().join("state.json")).expect("state"),
        )
        .expect("state JSON");
        let agent = workspace_state["active"]["provisioned"]["agentPath"]
            .as_str()
            .expect("provisioned agent path");
        let request = serde_json::to_string(&record["request"]).expect("request");
        let output = self.container_exec(
            record,
            &[agent, "lifecycle-cancel-owned", &request, timeout],
        );
        require_success(&output, "owned cancellation acknowledgement");
        serde_json::from_slice(&output.stdout).expect("inspection")
    }

    fn one_time_checkpoint(&self, record: &serde_json::Value) -> serde_json::Value {
        let path = format!(
            "{}/.cdenv-once-{}.json",
            record["request"]["stateDirectory"]
                .as_str()
                .expect("directory"),
            record["request"]["generation"]
                .as_str()
                .expect("generation")
        );
        let output = self.container_exec(record, &["cat", &path]);
        require_success(&output, "generation checkpoint");
        serde_json::from_slice(&output.stdout).expect("checkpoint JSON")
    }

    fn assert_recovery_required(&self) {
        let state: serde_json::Value = serde_json::from_slice(
            &fs::read(self.workspace_root().join("state.json")).expect("workspace state"),
        )
        .expect("state JSON");
        assert_eq!(state["active"]["lifecycle"]["indeterminate"], true);
        assert!(
            state["lastError"]
                .as_str()
                .is_some_and(|error| !error.is_empty())
        );
        let up = self.command("up");
        assert!(
            !up.status.success(),
            "uncertain work must not retry through up"
        );
        assert!(String::from_utf8_lossy(&up.stderr).contains("rebuild"));
    }

    fn assert_unverifiable_rebuild_blocked(&self, previous: &serde_json::Value) {
        let rebuild = self.command("rebuild");
        assert!(
            !rebuild.status.success(),
            "unverifiable active work must block replacement"
        );
        assert!(
            String::from_utf8_lossy(&rebuild.stderr)
                .contains("background lifecycle completion or cancellation could not be verified"),
            "unexpected rebuild failure: {}",
            String::from_utf8_lossy(&rebuild.stderr)
        );
        assert_eq!(
            self.record(),
            *previous,
            "failed quiescing must preserve the exact old execution"
        );
        let state: serde_json::Value = serde_json::from_slice(
            &fs::read(self.workspace_root().join("state.json")).expect("state"),
        )
        .expect("state JSON");
        assert_eq!(
            state["active"]["containerId"],
            previous["identity"]["container"]
        );
    }

    fn recover_after_uncertainty(&self, previous: &serde_json::Value) {
        self.clear_hook_readiness();
        for _ in 0..2 {
            let down = self.command("down");
            assert!(
                !down.status.success(),
                "uncertain down must report an incomplete shutdown"
            );
            self.assert_recovery_required();
            assert_eq!(
                fs::read(self.checkout.join(".active-starts")).expect("starts"),
                b"x"
            );
        }
        require_success(&self.command("rebuild"), "rebuild uncertain execution");
        self.wait_for_hook();
        let replacement = self.record();
        assert_ne!(
            previous["identity"]["generation"],
            replacement["identity"]["generation"]
        );
        assert_ne!(
            previous["request"]["ownership"]["execution"],
            replacement["request"]["ownership"]["execution"]
        );
        assert_eq!(
            fs::read(self.checkout.join(".active-starts")).expect("starts"),
            b"xx"
        );
        require_success(&self.command("down"), "down recovered generation");
        assert!(!contains_marker(&self.root));
    }
}

#[test]
fn packaged_active_lifecycle_cancels_on_down_and_rebuild_and_repeats_post_start() {
    let workflow = LifecycleWorkflow::create();
    let first = workflow.record();
    workflow.clear_hook_readiness();
    require_success(&workflow.command("down"), "cancel active hook on down");
    assert_eq!(
        fs::read(workflow.checkout.join(".active-stops")).expect("TERM acknowledgement"),
        b"stopped"
    );
    require_success(&workflow.command("up"), "up after cancellation");
    workflow.wait_for_hook();
    let second = workflow.record();
    assert_eq!(
        first["identity"]["generation"],
        second["identity"]["generation"]
    );
    assert_ne!(first["execId"], second["execId"]);
    assert_ne!(
        first["request"]["ownership"]["execution"],
        second["request"]["ownership"]["execution"]
    );
    assert_eq!(
        fs::read(workflow.checkout.join(".active-starts")).expect("starts"),
        b"xx"
    );
    workflow.clear_hook_readiness();
    require_success(&workflow.command("rebuild"), "rebuild cancels active hook");
    workflow.wait_for_hook();
    let replacement = workflow.record();
    assert_ne!(
        second["identity"]["generation"],
        replacement["identity"]["generation"]
    );
    assert_eq!(
        fs::read(workflow.checkout.join(".active-stops")).expect("stops"),
        b"stoppedstopped"
    );
    require_success(&workflow.command("down"), "final active hook down");
    assert_eq!(
        fs::read(workflow.checkout.join(".active-starts")).expect("starts"),
        b"xxx"
    );
    assert!(!contains_marker(&workflow.root));
}

#[test]
fn packaged_lifecycle_unconfirmed_start_remains_indeterminate_until_rebuild() {
    let workflow = LifecycleWorkflow::create();
    let mut record = workflow.record();
    assert_eq!(record["started"], true);
    // Simulate the real crash window after Docker starts the runner but before
    // the host durably confirms that start. The live work must remain unverified.
    record["started"] = serde_json::json!(false);
    fs::write(
        workflow
            .workspace_root()
            .join("runtime/lifecycle-exec.json"),
        serde_json::to_vec(&record).expect("record JSON"),
    )
    .expect("unconfirmed start");
    workflow.assert_unverifiable_rebuild_blocked(&record);
    workflow.recover_after_uncertainty(&record);
}

#[test]
fn packaged_lifecycle_runner_crash_preserves_unrelated_process_and_requires_rebuild() {
    let workflow = LifecycleWorkflow::create();
    let record = workflow.record();
    let state = workflow.checkpoint(&record);
    assert_eq!(state["phase"], "running");
    // This process is created by a separate Docker Exec, outside the hook's
    // owned process group. Cancellation must never use it as a fallback target.
    let witness = workflow.checkout.join(".unrelated-pid");
    let remote_witness = "/workspaces/credential-release-gate/.unrelated-pid";
    let container = record["identity"]["container"].as_str().expect("container");
    require_success(
        &run(
            Path::new("docker"),
            &[
                "exec",
                "--detach",
                container,
                "/bin/sh",
                "-c",
                "echo $$ > /workspaces/credential-release-gate/.unrelated-pid.tmp; mv /workspaces/credential-release-gate/.unrelated-pid.tmp /workspaces/credential-release-gate/.unrelated-pid; exec sleep 600",
            ],
            &[],
        ),
        "start unrelated process",
    );
    wait_for_path(&witness, "unrelated process");
    let unrelated_pid = fs::read_to_string(&witness).expect("witness PID");
    let unrelated_pid = unrelated_pid.trim();
    let runner_pid = state["runnerPid"]
        .as_u64()
        .expect("live fixture runner PID")
        .to_string();
    require_success(
        &workflow.container_exec(&record, &["/bin/kill", "-KILL", &runner_pid]),
        "crash owned runner",
    );
    let request = serde_json::to_string(&record["request"]).expect("request");
    // The provisioned executable path is authoritative, not guessed from an image layout.
    let workspace_state: serde_json::Value = serde_json::from_slice(
        &fs::read(workflow.workspace_root().join("state.json")).expect("state"),
    )
    .expect("state JSON");
    let agent = workspace_state["active"]["provisioned"]["agentPath"]
        .as_str()
        .expect("provisioned agent path");
    let acknowledgement =
        workflow.container_exec(&record, &[agent, "lifecycle-cancel-owned", &request, "0"]);
    require_success(&acknowledgement, "inspect crashed cancellation");
    let inspection: serde_json::Value =
        serde_json::from_slice(&acknowledgement.stdout).expect("inspection");
    assert_eq!(inspection["runnerActive"], false);
    assert_eq!(inspection["state"]["phase"], "failed");
    workflow.assert_unverifiable_rebuild_blocked(&record);
    require_success(
        &workflow.container_exec(&record, &["/bin/kill", "-0", unrelated_pid]),
        "unrelated process survived",
    );
    require_success(
        &workflow.container_exec(&record, &["test", "-f", remote_witness]),
        "unrelated marker survived",
    );
    workflow.recover_after_uncertainty(&record);
}

#[test]
fn packaged_one_time_pending_retry_skips_the_completed_prefix_in_a_fresh_execution() {
    let workflow = LifecycleWorkflow::with_one_time(Some((
        "test -S \"$SSH_AUTH_SOCK\" || exit 20; printf x >> .once-first; kill -STOP \"$PPID\"; printf '%s' \"$$\" > .once-ready.tmp; mv .once-ready.tmp .once-ready",
        "test -S \"$SSH_AUTH_SOCK\" && printf x >> .once-second",
    )));
    let first = workflow.record();
    let state = workflow.checkpoint(&first);
    let runner_pid = state["runnerPid"]
        .as_u64()
        .expect("fixture runner")
        .to_string();
    let child_pid =
        fs::read_to_string(workflow.checkout.join(".once-ready")).expect("exited fixture child");
    // Freeze the live runner before its next poll, then prove that its first
    // child has already exited. Cancellation must checkpoint that known success.
    require_success(
        &workflow.container_exec(
            &first,
            &[
                "/bin/sh",
                "-c",
                r#"
        i=0
        while [ "$i" -lt 100 ]; do
            case "$(cat /proc/"$1"/stat)" in *') Z '*) exit 0 ;; esac
            i=$((i+1)); sleep 0.01
        done
        exit 1
    "#,
                "fixture",
                &child_pid,
            ],
        ),
        "first child exited while runner is stopped",
    );
    let queued = workflow.cancel_owned(&first, "0");
    assert_eq!(queued["runnerActive"], true);
    require_success(
        &workflow.container_exec(&first, &["/bin/kill", "-CONT", &runner_pid]),
        "resume fixture runner",
    );
    let cancelled = workflow.cancel_owned(&first, "5000");
    assert_eq!(cancelled["runnerActive"], false);
    assert_eq!(cancelled["state"]["phase"], "cancelled");
    assert_eq!(cancelled["state"]["stageIndex"], 1);
    assert_eq!(cancelled["pendingOneTimeRetryable"], true);
    let checkpoint = workflow.one_time_checkpoint(&first);
    assert_eq!(checkpoint["completed"], 1);
    assert_eq!(checkpoint["phase"], "before");
    assert!(!workflow.checkout.join(".once-second").exists());
    require_success(
        &workflow.command("down"),
        "down definitely pending one-time work",
    );
    require_success(&workflow.command("up"), "retry pending one-time work");
    workflow.wait_for_hook();
    let retry = workflow.record();
    assert_eq!(
        first["identity"]["generation"],
        retry["identity"]["generation"]
    );
    assert_ne!(
        first["request"]["ownership"]["execution"],
        retry["request"]["ownership"]["execution"]
    );
    assert_eq!(
        fs::read(workflow.checkout.join(".once-first")).expect("first"),
        b"x"
    );
    assert_eq!(
        fs::read(workflow.checkout.join(".once-second")).expect("second"),
        b"x"
    );
    workflow.clear_hook_readiness();
    require_success(&workflow.command("down"), "down completed one-time work");
    require_success(&workflow.command("up"), "start after successful completion");
    workflow.wait_for_hook();
    assert_eq!(
        fs::read(workflow.checkout.join(".once-first")).expect("first"),
        b"x"
    );
    assert_eq!(
        fs::read(workflow.checkout.join(".once-second")).expect("second"),
        b"x"
    );
    assert_eq!(
        fs::read(workflow.checkout.join(".active-starts")).expect("starts"),
        b"xx"
    );
    require_success(
        &workflow.command("down"),
        "final pending-retry fixture down",
    );
    assert!(!contains_marker(&workflow.root));
}

#[test]
fn packaged_one_time_active_cancellation_retains_prefix_and_requires_rebuild() {
    let workflow = LifecycleWorkflow::with_one_time(Some((
        "test -S \"$SSH_AUTH_SOCK\" && printf x >> .once-first",
        "test -S \"$SSH_AUTH_SOCK\" || exit 20; printf x >> .once-started; touch .once-ready; if [ ! -f .once-release ]; then trap 'exit 0' TERM; while :; do sleep 1; done; fi",
    )));
    let first = workflow.record();
    let cancelled = workflow.cancel_owned(&first, "5000");
    assert_eq!(cancelled["runnerActive"], false);
    assert_eq!(cancelled["state"]["phase"], "indeterminate");
    assert_eq!(cancelled["state"]["stageIndex"], 1);
    assert_eq!(cancelled["state"]["commandIndex"], 0);
    assert_eq!(cancelled["pendingOneTimeRetryable"], false);
    let checkpoint = workflow.one_time_checkpoint(&first);
    assert_eq!(checkpoint["completed"], 1);
    assert_eq!(checkpoint["phase"], "indeterminate");
    for _ in 0..2 {
        assert!(!workflow.command("down").status.success());
        workflow.assert_recovery_required();
        assert_eq!(
            fs::read(workflow.checkout.join(".once-first")).expect("first"),
            b"x"
        );
        assert_eq!(
            fs::read(workflow.checkout.join(".once-started")).expect("started"),
            b"x"
        );
        assert!(!workflow.checkout.join(".active-starts").exists());
    }
    fs::write(
        workflow.checkout.join(".once-release"),
        b"allow replacement",
    )
    .expect("release");
    require_success(
        &workflow.command("rebuild"),
        "rebuild uncertain one-time work",
    );
    workflow.wait_for_hook();
    let replacement = workflow.record();
    assert_ne!(
        first["identity"]["generation"],
        replacement["identity"]["generation"]
    );
    assert_eq!(
        fs::read(workflow.checkout.join(".once-first")).expect("first"),
        b"xx"
    );
    assert_eq!(
        fs::read(workflow.checkout.join(".once-started")).expect("started"),
        b"xx"
    );
    assert_eq!(
        workflow.one_time_checkpoint(&replacement)["phase"],
        "complete"
    );
    require_success(&workflow.command("down"), "down rebuilt fixture");
    assert!(!contains_marker(&workflow.root));
}
