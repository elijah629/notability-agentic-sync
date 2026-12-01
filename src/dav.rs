use std::{
    io::{Read, Write},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use reqwest::{
    Method, StatusCode,
    blocking::{Body, Client, RequestBuilder, Response},
    header,
};
use roxmltree::Node;
use url::Url;

const PROPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getetag/><d:getlastmodified/><d:getcontentlength/></d:prop></d:propfind>"#;
const XML_LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Remote(pub Vec<String>);

impl Remote {
    pub fn root(name: &str) -> Self {
        Self(vec![name.to_owned()])
    }
    pub fn child(&self, name: &str) -> Self {
        let mut parts = self.0.clone();
        parts.push(name.to_owned());
        Self(parts)
    }
    pub fn parent(&self) -> Self {
        Self(self.0[..self.0.len() - 1].to_vec())
    }
    pub fn name(&self) -> &str {
        self.0.last().map(String::as_str).unwrap_or("")
    }
    pub fn display(&self) -> String {
        self.0.join("/")
    }
    pub fn link(&self) -> String {
        self.0
            .iter()
            .map(|part| encode(part))
            .collect::<Vec<_>>()
            .join("/")
    }
}

pub fn encode(part: &str) -> String {
    // Keep conventional characters readable while still quoting slashes, percent signs and Markdown delimiters.
    const SAFE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    utf8_percent_encode(part, SAFE).to_string()
}

fn segments(url: &Url) -> Result<Vec<String>> {
    let path = url.path().trim_end_matches('/');
    path.strip_prefix('/')
        .unwrap_or(path)
        .split('/')
        .filter(|_| !path.is_empty())
        .map(|part| {
            let decoded = percent_decode_str(part).decode_utf8()?.into_owned();
            ensure!(
                !matches!(decoded.as_str(), "" | "." | "..")
                    && !decoded.contains(['/', '\\', '\0']),
                "Invalid WebDAV path segment"
            );
            Ok(decoded)
        })
        .collect()
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Revision {
    pub etag: Option<String>,
    pub modified: Option<String>,
    pub size: Option<u64>,
}

impl Revision {
    pub fn validator(&self) -> Option<String> {
        if self.etag.is_some() || self.modified.is_some() {
            Some(format!(
                "{:?}:{:?}:{:?}",
                self.etag, self.modified, self.size
            ))
        } else {
            None
        }
    }

    fn strong_etag(&self) -> Option<&str> {
        self.etag
            .as_deref()
            .filter(|etag| etag.starts_with('"') && etag.ends_with('"'))
    }
}

#[derive(Debug)]
pub struct Resource {
    pub path: Remote,
    pub folder: bool,
    pub revision: Revision,
}

pub struct Dav {
    client: Client,
    root: Url,
    base: Vec<String>,
    credentials: Option<(String, String)>,
}

fn safe_request_error(error: reqwest::Error) -> anyhow::Error {
    error.without_url().into()
}

impl Dav {
    pub fn new(
        mut root: Url,
        credentials: Option<(String, String)>,
        allow_http: bool,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self> {
        ensure!(
            root.host().is_some()
                && (root.scheme() == "https" || allow_http && root.scheme() == "http"),
            "Use HTTPS for WebDAV, or explicitly allow HTTP for a trusted local server"
        );
        ensure!(
            root.username().is_empty()
                && root.password().is_none()
                && root.query().is_none()
                && root.fragment().is_none(),
            "WebDAV URL must contain only the server and share path"
        );
        let base = segments(&root)?;
        if !root.path().ends_with('/') {
            root.path_segments_mut()
                .map_err(|_| anyhow!("Invalid WebDAV URL"))?
                .push("");
        }
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(1800));
        if let Some(pem) = ca_pem {
            builder = builder.add_root_certificate(
                reqwest::Certificate::from_pem(pem).context("Read WebDAV CA PEM")?,
            );
        }
        Ok(Self {
            client: builder.build()?,
            root,
            base,
            credentials,
        })
    }

    fn url(&self, path: &Remote, folder: bool) -> Url {
        let mut url = self.root.clone();
        {
            let mut segments = url.path_segments_mut().expect("Validated WebDAV base URL");
            segments.pop_if_empty();
            segments.extend(path.0.iter().map(String::as_str));
            if folder {
                segments.push("");
            }
        }
        url
    }

    fn request(&self, method: &str, path: &Remote, folder: bool) -> RequestBuilder {
        let request = self.client.request(
            Method::from_bytes(method.as_bytes()).expect("Static WebDAV method"),
            self.url(path, folder),
        );
        match &self.credentials {
            Some((name, password)) => request.basic_auth(name, Some(password)),
            None => request,
        }
    }

    fn href(&self, href: &str, reference: &Url) -> Result<Remote> {
        // Validate before joining because URL resolution removes dot segments.
        ensure!(
            !href.split('/').any(|part| {
                matches!(
                    percent_decode_str(part).decode_utf8().as_deref(),
                    Ok("." | "..")
                )
            }),
            "WebDAV returned a traversal path"
        );
        let url = reference.join(href)?;
        ensure!(
            self.root.origin() == url.origin()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "WebDAV returned a foreign resource URL"
        );
        let path = segments(&url)?;
        Ok(Remote(
            path.strip_prefix(self.base.as_slice())
                .context("WebDAV returned a resource outside the share")?
                .to_vec(),
        ))
    }

    fn propfind(&self, path: &Remote, folder: bool, depth: &str) -> Result<Vec<Resource>> {
        let response = self
            .request("PROPFIND", path, folder)
            .header("Depth", depth)
            .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(PROPS)
            .send()
            .map_err(safe_request_error)?;
        ensure!(
            response.status() == StatusCode::MULTI_STATUS,
            "PROPFIND failed for {} (HTTP {})",
            path.display(),
            response.status()
        );
        let mut body = String::new();
        response.take(XML_LIMIT + 1).read_to_string(&mut body)?;
        ensure!(
            body.len() as u64 <= XML_LIMIT,
            "WebDAV response exceeded 32 MiB"
        );
        let document = roxmltree::Document::parse(&body)?;
        let root = document.root_element();
        ensure!(
            root.has_tag_name(("DAV:", "multistatus")),
            "Invalid WebDAV multistatus response"
        );
        let reference = self.url(path, folder);
        let mut resources = Vec::new();
        for entry in root
            .children()
            .filter(|node| node.has_tag_name(("DAV:", "response")))
        {
            let href = child(entry, "href")
                .and_then(|node| node.text())
                .context("WebDAV response has no href")?;
            let mut revision = Revision::default();
            let mut folder = None;
            for props in entry
                .children()
                .filter(|node| node.has_tag_name(("DAV:", "propstat")))
            {
                let status = child(props, "status")
                    .and_then(|node| node.text())
                    .unwrap_or("");
                if !matches!(
                    status
                        .split_whitespace()
                        .nth(1)
                        .and_then(|code| code.parse::<u16>().ok()),
                    Some(200..=299)
                ) {
                    continue;
                }
                let Some(prop) = child(props, "prop") else {
                    continue;
                };
                if let Some(kind) = child(prop, "resourcetype") {
                    folder = Some(child(kind, "collection").is_some());
                }
                revision.etag = child(prop, "getetag")
                    .and_then(|node| node.text())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or(revision.etag);
                revision.modified = child(prop, "getlastmodified")
                    .and_then(|node| node.text())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or(revision.modified);
                revision.size = child(prop, "getcontentlength")
                    .and_then(|node| node.text())
                    .and_then(|s| s.trim().parse().ok())
                    .or(revision.size);
            }
            let remote = self.href(href, &reference)?;
            ensure!(
                remote.0.starts_with(&path.0)
                    && remote.0.len() <= path.0.len() + usize::from(depth == "1"),
                "Unexpected resource in WebDAV listing"
            );
            let folder =
                folder.context("WebDAV did not provide resourcetype for a listed resource")?;
            resources.push(Resource {
                path: remote,
                folder,
                revision,
            });
        }
        Ok(resources)
    }

    pub fn list(&self, path: &Remote) -> Result<Vec<Resource>> {
        let mut entries = self.propfind(path, true, "1")?;
        ensure!(
            entries
                .iter()
                .any(|entry| &entry.path == path && entry.folder),
            "WebDAV collection missing from its own listing"
        );
        entries.retain(|entry| &entry.path != path);
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        ensure!(
            entries.windows(2).all(|pair| pair[0].path != pair[1].path),
            "Duplicate resource in WebDAV listing"
        );
        Ok(entries)
    }

    pub fn stat(&self, path: &Remote, folder: bool) -> Result<Resource> {
        let mut entries = self.propfind(path, folder, "0")?;
        ensure!(
            entries.len() == 1 && entries[0].folder == folder,
            "Unexpected WebDAV resource type"
        );
        Ok(entries.remove(0))
    }

    pub fn download(
        &self,
        path: &Remote,
        revision: &Revision,
        size_limit: u64,
        out: &mut impl Write,
    ) -> Result<Revision> {
        let mut request = self
            .request("GET", path, false)
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(etag) = revision.strong_etag() {
            request = request.header(header::IF_MATCH, etag);
        }
        let response = request.send().map_err(safe_request_error)?;
        ensure!(
            response.status() == StatusCode::OK,
            "GET failed (HTTP {})",
            response.status()
        );
        ensure!(
            response
                .content_length()
                .is_none_or(|size| size <= size_limit),
            "Backup exceeds configured download limit"
        );
        let length = std::io::copy(&mut response.take(size_limit + 1), out)?;
        ensure!(
            length <= size_limit,
            "Backup exceeds configured download limit"
        );
        ensure!(
            revision.size.is_none_or(|size| size == length),
            "Backup size changed while downloading"
        );
        let current = self.stat(path, false)?.revision;
        ensure!(&current == revision, "Backup changed while downloading");
        Ok(current)
    }

    pub fn ensure_folder(&self, path: &Remote) -> Result<()> {
        let mut parent = Remote(Vec::new());
        for part in &path.0 {
            parent = parent.child(part);
            let response = self
                .request("MKCOL", &parent, true)
                .send()
                .map_err(safe_request_error)?;
            match response.status() {
                StatusCode::CREATED => {}
                StatusCode::METHOD_NOT_ALLOWED | StatusCode::CONFLICT | StatusCode::FORBIDDEN => {
                    self.stat(&parent, true)?;
                }
                status => bail!("MKCOL failed for {} (HTTP {status})", parent.display()),
            }
        }
        Ok(())
    }

    pub fn publish(&self, dst: &Remote, body: impl Into<Body>, content_type: &str) -> Result<()> {
        ensure!(
            dst.0.first().is_some_and(|part| part == "Library"),
            "Publish target must be under Library"
        );
        let nonce = tempfile::Builder::new().prefix("staging-").tempfile()?;
        let name = nonce
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .context("Invalid staging name")?;
        let temporary = dst.parent().child(&format!(".{name}"));
        let response = self
            .request("PUT", &temporary, false)
            .header(header::IF_NONE_MATCH, "*")
            .header(header::CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .map_err(safe_request_error)?;
        check(response, "stage upload")?;
        let result = (|| {
            let response = self
                .request("MOVE", &temporary, false)
                .header("Destination", self.url(dst, false).as_str())
                .header("Overwrite", "T")
                .send()
                .map_err(safe_request_error)?;
            check(response, "publish staged file")
        })();
        if result.is_err() {
            let _ = self.request("DELETE", &temporary, false).send();
        }
        result
    }
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|child| child.has_tag_name(("DAV:", name)))
}

fn check(response: Response, action: &str) -> Result<()> {
    let status = response.status();
    ensure!(
        matches!(
            status,
            StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT
        ),
        "WebDAV could not {action} (HTTP {status})"
    );
    Ok(())
}
