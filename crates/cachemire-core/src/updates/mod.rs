//! Looking for a newer release of the app on GitHub and fetching its installer. The stable channel
//! looks among the stable releases, the beta channel among the betas too; a dev build looks for none.

use std::time::Duration;

use semver::Version;
use serde_json::Value;

/// Why looking for a release, or fetching its installer, failed.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error(transparent)]
    Http(#[from] ureq::Error),
    #[error("GitHub answered {status} to GET {url}{details}")]
    Status { status: u16, url: String, details: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("the downloaded installer doesn't match its SHA-256 checksum")]
    Checksum,
    #[error("the release has no SHA-256 checksum for {0}")]
    NoChecksum(String),
}

/// The GitHub repository the releases live in.
pub const REPO: &str = "iRed4321/Cachemire";

/// What kind of releases a running version follows.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Channel {
    Dev,
    Beta,
    Stable,
}

impl Channel {
    pub fn of(version: &Version) -> Self {
        match version.pre.as_str() {
            "" => Self::Stable,
            "dev" => Self::Dev,
            _ => Self::Beta,
        }
    }

    /// The channel's name in the settings file.
    pub fn code(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Beta => "beta",
            Self::Stable => "stable",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        [Self::Dev, Self::Beta, Self::Stable].into_iter().find(|channel| channel.code() == code)
    }

    /// Whether a release of `version` is offered on this channel: the beta channel takes the
    /// stable releases too.
    pub fn offers(self, version: &Version) -> bool {
        match self {
            Self::Stable => version.pre.is_empty(),
            Self::Beta => matches!(Self::of(version), Self::Beta | Self::Stable),
            Self::Dev => false,
        }
    }
}

/// A published release.
#[derive(Clone, Debug)]
pub struct Release {
    pub version: Version,
    /// The release's page on GitHub.
    pub page: String,
    /// The MSI installer attached to it, when it has one.
    pub installer: Option<String>,
    /// The installer's SHA-256 (hex), when GitHub gives it.
    pub installer_sha256: Option<String>,
}

pub fn repo_url() -> String {
    format!("https://github.com/{REPO}")
}

const USER_AGENT: &str = "cachemire";

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).user_agent(USER_AGENT).tls_config(tls()).build().into()
}

/// TLS on `ring`, the provider the rest of the app uses.
fn tls() -> ureq::tls::TlsConfig {
    let provider = std::sync::Arc::new(crate::connection::tls::ring_provider());
    ureq::tls::TlsConfig::builder().unversioned_rustls_crypto_provider(provider).build()
}

/// GETs `url` as text; a non-2xx answer is an error carrying GitHub's message and rate-limit headers.
fn get_text(url: &str, accept: &str) -> Result<String, UpdateError> {
    let mut response = agent().get(url).header("Accept", accept).config().http_status_as_error(false).build().call()?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response.body_mut().read_to_string()?);
    }
    let headers = ["retry-after", "x-ratelimit-limit", "x-ratelimit-remaining", "x-ratelimit-reset", "x-ratelimit-resource"]
        .iter()
        .filter_map(|name| Some(format!("{name}={}", response.headers().get(*name)?.to_str().ok()?)))
        .collect::<Vec<_>>()
        .join(" ");
    let body = response.body_mut().read_to_string().unwrap_or_default();
    let body: String = body.chars().take(500).collect();
    Err(UpdateError::Status { status, url: url.to_string(), details: format!(" [{headers}] {body}") })
}

/// The newest release newer than `current` among those `channel` offers, if any. When the API
/// refuses (403/429, e.g. its per-IP rate limit), the releases feed is read instead.
pub fn newer_release(current: &Version, channel: Channel) -> Result<Option<Release>, UpdateError> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=50");
    tracing::info!(%url, %current, channel = channel.code(), user_agent = USER_AGENT, "looking for a release");
    match get_text(&url, "application/vnd.github+json") {
        Ok(body) => {
            let listed: Value = serde_json::from_str(&body)?;
            Ok(newest_offered(listed.as_array().map(Vec::as_slice).unwrap_or_default(), current, channel))
        }
        Err(error @ UpdateError::Status { status: 403 | 429, .. }) => {
            tracing::warn!("the releases API refused, reading the releases feed instead: {error}");
            let feed = get_text(&format!("https://github.com/{REPO}/releases.atom"), "application/atom+xml")?;
            Ok(newest_offered(&releases_from_feed(&feed), current, channel))
        }
        Err(error) => Err(error),
    }
}

/// The releases of GitHub's Atom feed, shaped like the API's (the installer is named by convention).
fn releases_from_feed(feed: &str) -> Vec<Value> {
    let prefix = format!("https://github.com/{REPO}/releases/tag/");
    feed.split("href=\"")
        .skip(1)
        .filter_map(|rest| {
            let link = &rest[..rest.find('"')?];
            let tag = link.strip_prefix(&prefix)?;
            let version = tag.trim_start_matches('v');
            Some(serde_json::json!({
                "tag_name": tag,
                "html_url": link,
                "assets": [{
                    "name": format!("Cachemire-{version}-x64.msi"),
                    "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/Cachemire-{version}-x64.msi"),
                }],
            }))
        })
        .collect()
}

/// The newest of GitHub's `releases` that `channel` offers and is newer than `current`.
fn newest_offered(releases: &[Value], current: &Version, channel: Channel) -> Option<Release> {
    releases
        .iter()
        .filter_map(parse_release)
        .filter(|r| channel.offers(&r.version) && r.version > *current)
        .max_by(|a, b| a.version.cmp(&b.version))
}

fn parse_release(item: &Value) -> Option<Release> {
    if item["draft"].as_bool() == Some(true) {
        return None;
    }
    let version = Version::parse(item["tag_name"].as_str()?.trim_start_matches('v')).ok()?;
    let asset = item["assets"].as_array()?.iter().find(|a| a["name"].as_str().is_some_and(|n| n.ends_with(".msi")));
    let installer = asset.and_then(|a| a["browser_download_url"].as_str()).map(str::to_string);
    let installer_sha256 = asset.and_then(|a| a["digest"].as_str()?.strip_prefix("sha256:")).map(str::to_string);
    Some(Release { version, page: item["html_url"].as_str()?.to_string(), installer, installer_sha256 })
}

/// Downloads `name`, a file of the release `version`, to a temporary folder and returns its path;
/// it must match its line of the release's `SHA256SUMS`.
#[cfg(windows)]
pub fn download(version: &Version, name: &str) -> Result<std::path::PathBuf, UpdateError> {
    let url = format!("https://github.com/{REPO}/releases/download/v{version}");
    let sums = get_text(&format!("{url}/SHA256SUMS"), "*/*")?;
    let sha256 = checksum_of(&sums, name).ok_or_else(|| UpdateError::NoChecksum(name.to_string()))?;
    download_installer(&format!("{url}/{name}"), Some(sha256))
}

/// The checksum `sums` (`sha256sum`'s lines) gives for the file `name`.
#[cfg(windows)]
fn checksum_of<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    sums.lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        .find_map(|(sum, file)| (file.trim_start_matches([' ', '*']).trim_end() == name && sum.len() == 64).then_some(sum))
}

/// Downloads the installer to a temporary folder and returns its path. It's written under
/// a `.part` name first, renamed once whole and matching `sha256` (hex) when there is one.
#[cfg(windows)]
pub fn download_installer(url: &str, sha256: Option<&str>) -> Result<std::path::PathBuf, UpdateError> {
    let dir = std::env::temp_dir().join("cachemire-update");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(url.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("Cachemire.msi"));
    let part = path.with_added_extension("part");
    let written = write_checked(url, &part, sha256);
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written?;
    std::fs::rename(&part, &path)?;
    Ok(path)
}

/// Writes what `url` answers to `path`, failing when it doesn't hash to `sha256`.
#[cfg(windows)]
fn write_checked(url: &str, path: &std::path::Path, sha256: Option<&str>) -> Result<(), UpdateError> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};

    let mut response = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(15 * 60)))
        .user_agent(USER_AGENT)
        .tls_config(tls())
        .build()
        .new_agent()
        .get(url)
        .call()?;
    let mut reader = response.body_mut().as_reader();
    let mut file = std::fs::File::create(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])?;
    }
    file.sync_all()?;
    let actual: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    match sha256 {
        Some(expected) if !expected.eq_ignore_ascii_case(&actual) => Err(UpdateError::Checksum),
        _ => Ok(()),
    }
}

/// Starts the Windows Installer on the MSI with a progress bar only, from a hidden PowerShell
/// that outlives this process: once the installer is done, it reopens `app` (unless the
/// installer's Restart Manager already did), as the user, not as administrator.
#[cfg(windows)]
pub fn run_installer(path: &std::path::Path, app: &std::path::Path) -> Result<(), UpdateError> {
    use base64::Engine;
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = update_script(path, app);
    let encoded: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"])
        .arg(base64::engine::general_purpose::STANDARD.encode(encoded))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

/// The PowerShell of `run_installer` (Windows): `msiexec /passive` on `msi`, waited for, then `app` started
/// again when no process of that name runs.
pub fn update_script(msi: &std::path::Path, app: &std::path::Path) -> String {
    // inside single quotes, PowerShell only gives a meaning to a doubled quote
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let name = app.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    format!(
        "$msi = {msi}; $app = {app}; \
         Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/i', ('\"' + $msi + '\"'), '/passive', '/norestart') -Wait; \
         Start-Sleep -Seconds 2; \
         if (-not (Get-Process -Name {name} -ErrorAction SilentlyContinue)) {{ Start-Process -FilePath $app }}",
        msi = quote(&msi.display().to_string()),
        app = quote(&app.display().to_string()),
        name = quote(&name),
    )
}

#[cfg(test)]
mod tests;
