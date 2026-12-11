//! `GET /v1/forge/media`: an image a Forge serves, fetched with the Server's
//! own credentials from GitHub's media hosts alone, its redirects followed
//! by hand with the credential dropped once one leaves them, passed on only
//! as one of four image formats of at most 10 MiB, and reached past a Git
//! LFS pointer or an organisation's single sign-on.

use reqwest::{Method, StatusCode, header};
use serde_json::Value;
use shaman::forge::MEDIA_BYTES;

use super::{fixture::access_to, server::Started};
use crate::support::fake_github::{FakeGithub, FakeResponse, Flavor, PNG};

const TOKEN: &str = "ghp_media_secret";
/// One of GitHub's S3 buckets, by the name GitHub's own buckets go by.
const S3_BUCKET: &str = "github-production-user-asset-6210df.s3.amazonaws.com";

/// GitHub as an image's hosts serve it, each a fake of its own.
struct Hosts {
    api: FakeGithub,
    web: FakeGithub,
    raw: FakeGithub,
    lfs: FakeGithub,
    objects: FakeGithub,
    signed: FakeGithub,
    started: Started,
}

impl Hosts {
    async fn start(channel: &str) -> Self {
        let api = FakeGithub::start(Flavor::DotCom).await;
        let web = FakeGithub::start(Flavor::DotCom).await;
        let raw = FakeGithub::start(Flavor::DotCom).await;
        let lfs = FakeGithub::start(Flavor::DotCom).await;
        let objects = FakeGithub::start(Flavor::DotCom).await;
        let signed = FakeGithub::start(Flavor::DotCom).await;
        let access = access_to(&api, &[("GH_TOKEN", TOKEN)])
            .with_origin("github.com", web.origin())
            .with_origin("raw.githubusercontent.com", raw.origin())
            .with_origin("media.githubusercontent.com", lfs.origin())
            .with_origin("objects.githubusercontent.com", objects.origin())
            .with_origin(S3_BUCKET, objects.origin())
            .with_origin("private-user-images.githubusercontent.com", signed.origin());
        let started = Started::new(channel, access).await;
        Self {
            api,
            web,
            raw,
            lfs,
            objects,
            signed,
            started,
        }
    }

    async fn media(&self, url: &str, repo: Option<&str>) -> reqwest::Response {
        let descriptor = self.started.server.descriptor();
        let mut query = vec![("url", url)];
        if let Some(repo) = repo {
            query.push(("repo", repo));
        }
        crate::support::loopback_client()
            .get(format!("{}/v1/forge/media", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .query(&query)
            .send()
            .await
            .unwrap()
    }

    fn no_host_was_asked(&self) {
        for fake in [&self.web, &self.raw, &self.lfs, &self.objects, &self.signed] {
            assert!(fake.requests().is_empty(), "{:?}", fake.requests());
        }
    }
}

async fn refusal(answer: reqwest::Response, status: StatusCode) -> Value {
    assert_eq!(answer.status(), status);
    answer.json().await.unwrap()
}

#[tokio::test]
async fn an_upload_is_fetched_with_the_token_and_its_redirect_without_it() {
    let hosts = Hosts::start("forge-media-upload").await;
    hosts.web.on_path(
        Method::GET,
        "/user-attachments/assets/abc",
        FakeResponse::redirect("https://objects.githubusercontent.com/o/abc?X-Amz-Signature=1"),
    );
    hosts
        .objects
        .on_path(Method::GET, "/o/abc", FakeResponse::png());
    let answer = hosts
        .media("https://github.com/user-attachments/assets/abc", None)
        .await;
    assert_eq!(answer.status(), StatusCode::OK);
    let headers = answer.headers().clone();
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(
        headers[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .starts_with("private"),
        "{headers:?}"
    );
    assert_eq!(answer.bytes().await.unwrap().as_ref(), PNG);
    assert_eq!(
        hosts.web.authorizations(),
        [Some(format!("Bearer {TOKEN}"))]
    );
    hosts.objects.assert_no_authorization();
    hosts.started.shutdown().await;
}

/// A host that needs no configuration for its credential needs none for its
/// images, and none but it is taken for one.
#[tokio::test]
async fn an_image_of_the_host_gh_host_names_is_fetched_with_its_token() {
    let enterprise = FakeGithub::start(Flavor::DotCom).await;
    enterprise.on_path(Method::GET, "/o/r/a.png", FakeResponse::png());
    let access = access_to(
        &enterprise,
        &[
            ("GH_HOST", "ghe.corp.example"),
            ("GH_ENTERPRISE_TOKEN", TOKEN),
        ],
    )
    .with_origin("media.ghe.corp.example", enterprise.origin())
    .with_origin("other.corp.example", enterprise.origin());
    let started = Started::new("forge-media-gh-host", access).await;
    let media = async |url: &str| {
        let descriptor = started.server.descriptor();
        crate::support::loopback_client()
            .get(format!("{}/v1/forge/media", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .query(&[("url", url)])
            .send()
            .await
            .unwrap()
    };
    let refused = media("https://other.corp.example/o/r/a.png").await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(enterprise.requests().is_empty());
    let answer = media("https://media.ghe.corp.example/o/r/a.png").await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(
        enterprise.authorizations(),
        [Some(format!("Bearer {TOKEN}"))]
    );
    started.shutdown().await;
}

/// So is one of a tenant of GitHub's own cloud.
#[tokio::test]
async fn an_image_of_a_tenant_of_githubs_cloud_is_fetched_with_its_token() {
    let tenant = FakeGithub::start(Flavor::DotCom).await;
    tenant.on_path(Method::GET, "/o/r/a.png", FakeResponse::png());
    let access = access_to(&tenant, &[("GH_HOST", "acme.ghe.com"), ("GH_TOKEN", TOKEN)])
        .with_origin("media.acme.ghe.com", tenant.origin());
    let started = Started::new("forge-media-tenant", access).await;
    let descriptor = started.server.descriptor();
    let answer = crate::support::loopback_client()
        .get(format!("{}/v1/forge/media", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .query(&[("url", "https://media.acme.ghe.com/o/r/a.png")])
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    started.shutdown().await;
}

#[tokio::test]
async fn a_url_beyond_github_s_media_is_refused_without_asking_anyone() {
    let hosts = Hosts::start("forge-media-allowlist").await;
    for url in [
        "http://github.com/user-attachments/assets/abc",
        "https://evil.example/image.png",
        "https://github.com.evil.example/user-attachments/assets/abc",
        "https://token@github.com/user-attachments/assets/abc",
        "https://user:pass@raw.githubusercontent.com/o/r/main/a.png",
        "https://github.com:8443/user-attachments/assets/abc",
        "https://127.0.0.1/a.png",
        "https://169.254.169.254/latest/meta-data",
        "https://[::1]/a.png",
        "https://github.com/settings/tokens",
        "file:///etc/passwd",
        "not a url",
    ] {
        let refused = refusal(hosts.media(url, None).await, StatusCode::BAD_REQUEST).await;
        assert_eq!(refused["code"], "forge_media_refused", "{url}");
    }
    hosts.no_host_was_asked();
    hosts.api.assert_no_authorization();
    hosts.started.shutdown().await;
}

#[tokio::test]
async fn a_redirect_out_of_bounds_is_refused_before_it_is_followed() {
    let hosts = Hosts::start("forge-media-redirects").await;
    for (at, location) in [
        "http://objects.githubusercontent.com/o/plain",
        "https://evil.example/o/abc",
        "https://user:pass@objects.githubusercontent.com/o/abc",
        "https://169.254.169.254/latest/meta-data",
        "https://objects.githubusercontent.com:444/o/abc",
    ]
    .into_iter()
    .enumerate()
    {
        let path = format!("/user-attachments/assets/r{at}");
        hosts
            .web
            .on_path(Method::GET, &path, FakeResponse::redirect(location));
        let refused = refusal(
            hosts
                .media(&format!("https://github.com{path}"), None)
                .await,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(refused["code"], "forge_media_refused", "{location}");
    }
    assert!(hosts.objects.requests().is_empty());

    // Three hops are followed, and no fourth.
    let chain = |name: &str, hops: usize| {
        for hop in 0..hops {
            hosts.raw.on_path(
                Method::GET,
                &format!("/o/r/main/{name}{hop}.png"),
                FakeResponse::redirect(&format!(
                    "https://raw.githubusercontent.com/o/r/main/{name}{}.png",
                    hop + 1
                )),
            );
        }
        hosts.raw.on_path(
            Method::GET,
            &format!("/o/r/main/{name}{hops}.png"),
            FakeResponse::png(),
        );
    };
    chain("three", 3);
    chain("four", 4);
    let followed = hosts
        .media(
            "https://raw.githubusercontent.com/o/r/main/three0.png",
            None,
        )
        .await;
    assert_eq!(followed.status(), StatusCode::OK);
    let refused = hosts
        .media("https://raw.githubusercontent.com/o/r/main/four0.png", None)
        .await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(hosts.raw.requests_to_path("/o/r/main/four4.png").is_empty());
    hosts.started.shutdown().await;
}

#[tokio::test]
async fn only_an_image_of_shaman_s_four_formats_up_to_ten_mib_is_passed_on() {
    let hosts = Hosts::start("forge-media-formats").await;
    let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec();
    hosts.raw.on_path(
        Method::GET,
        "/o/r/main/a.gif",
        FakeResponse::bytes("application/octet-stream", gif.clone()),
    );
    hosts.raw.on_path(
        Method::GET,
        "/o/r/main/a.svg",
        FakeResponse::bytes(
            "image/svg+xml",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>",
        ),
    );
    hosts.raw.on_path(
        Method::GET,
        "/o/r/main/page.png",
        FakeResponse::bytes("text/html", "<html>not an image</html>"),
    );
    let mut huge = PNG.to_vec();
    huge.resize(MEDIA_BYTES + 1, 0);
    hosts.raw.on_path(
        Method::GET,
        "/o/r/main/huge.png",
        FakeResponse::bytes("image/png", huge),
    );
    let mut largest = PNG.to_vec();
    largest.resize(MEDIA_BYTES, 0);
    hosts.raw.on_path(
        Method::GET,
        "/o/r/main/largest.png",
        FakeResponse::bytes("image/png", largest),
    );

    // Typed by its own bytes, not by what the host said.
    let answer = hosts
        .media("https://github.com/o/r/blob/main/a.gif", None)
        .await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.headers()[header::CONTENT_TYPE], "image/gif");
    assert_eq!(answer.bytes().await.unwrap().as_ref(), gif.as_slice());
    for (path, status) in [
        ("a.svg", StatusCode::UNSUPPORTED_MEDIA_TYPE),
        ("page.png", StatusCode::UNSUPPORTED_MEDIA_TYPE),
        ("huge.png", StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let refused = refusal(
            hosts
                .media(
                    &format!("https://raw.githubusercontent.com/o/r/main/{path}"),
                    None,
                )
                .await,
            status,
        )
        .await;
        assert_eq!(refused["code"], "forge_media_refused", "{path}");
    }
    let largest = hosts
        .media(
            "https://raw.githubusercontent.com/o/r/main/largest.png",
            None,
        )
        .await;
    assert_eq!(largest.status(), StatusCode::OK);
    assert_eq!(largest.bytes().await.unwrap().len(), MEDIA_BYTES);
    hosts.started.shutdown().await;
}

#[tokio::test]
async fn a_git_lfs_pointer_is_followed_to_its_object() {
    let hosts = Hosts::start("forge-media-lfs").await;
    hosts.raw.on_path(
        Method::GET,
        "/o/r/main/diagram.png",
        FakeResponse::lfs_pointer(PNG),
    );
    hosts.lfs.on_path(
        Method::GET,
        "/media/o/r/main/diagram.png",
        FakeResponse::png(),
    );
    let answer = hosts
        .media("https://github.com/o/r/raw/main/diagram.png", None)
        .await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.bytes().await.unwrap().as_ref(), PNG);
    assert_eq!(hosts.lfs.requests().len(), 1);
    hosts.started.shutdown().await;
}

#[tokio::test]
async fn an_upload_behind_single_sign_on_is_fetched_by_the_url_github_signs_for_it() {
    let hosts = Hosts::start("forge-media-sso").await;
    hosts.web.on_path(
        Method::GET,
        "/user-attachments/assets/sso",
        FakeResponse::saml_sso_page(),
    );
    let signed = "https://private-user-images.githubusercontent.com/1/sso.png?jwt=eyJsigned";
    hosts.api.on(
        Method::POST,
        "/markdown",
        FakeResponse::markdown_with_image(signed),
    );
    hosts
        .signed
        .on_path(Method::GET, "/1/sso.png", FakeResponse::png());
    for _ in 0..2 {
        let answer = hosts
            .media(
                "https://github.com/user-attachments/assets/sso",
                Some("acme/private"),
            )
            .await;
        assert_eq!(answer.status(), StatusCode::OK);
        assert_eq!(answer.bytes().await.unwrap().as_ref(), PNG);
    }
    // The signed URL was asked for once, in the repository's context, and
    // kept; the signed image was fetched with no token.
    let rendered = hosts.api.requests_to_path("/markdown");
    assert_eq!(rendered.len(), 1);
    let asked: Value = serde_json::from_slice(&rendered[0].body).unwrap();
    assert_eq!(asked["context"], "acme/private");
    assert_eq!(asked["mode"], "gfm");
    assert_eq!(
        asked["text"],
        "![](https://github.com/user-attachments/assets/sso)"
    );
    hosts.signed.assert_no_authorization();
    assert_eq!(hosts.signed.requests().len(), 2);

    // Without a repository to render it in, the sign-in page is no image.
    let without = hosts
        .media("https://github.com/user-attachments/assets/sso", None)
        .await;
    assert_eq!(without.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    hosts.started.shutdown().await;
}

#[tokio::test]
async fn github_s_object_storage_is_reached_only_as_github_s_own_redirect() {
    let hosts = Hosts::start("forge-media-s3").await;
    hosts.web.on_path(
        Method::GET,
        "/user-attachments/assets/s3",
        FakeResponse::redirect(&format!("https://{S3_BUCKET}/1/a.png?X-Amz-Signature=1")),
    );
    hosts
        .objects
        .on_path(Method::GET, "/1/a.png", FakeResponse::png());

    // Asked for directly, a bucket of that name is anyone's.
    let refused = hosts
        .media(&format!("https://{S3_BUCKET}/1/a.png"), None)
        .await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(hosts.objects.requests().is_empty());

    // Reached by GitHub's own redirect, it is GitHub's, and is sent no token.
    let answer = hosts
        .media("https://github.com/user-attachments/assets/s3", None)
        .await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.bytes().await.unwrap().as_ref(), PNG);
    hosts.objects.assert_no_authorization();
    hosts.started.shutdown().await;
}

#[tokio::test]
async fn an_enterprise_host_on_its_own_port_serves_media_from_its_media_subdomains_alone() {
    const TOKEN: &str = "ghe_enterprise_media";
    let api = FakeGithub::start(Flavor::Enterprise).await;
    let media = FakeGithub::start(Flavor::Enterprise).await;
    let pages = FakeGithub::start(Flavor::Enterprise).await;
    api.on(
        Method::GET,
        "/user",
        FakeResponse::json(serde_json::json!({ "login": "corp-me" })),
    );
    media.on_path(Method::GET, "/user/1/files/a.png", FakeResponse::png());
    pages.on_path(Method::GET, "/a.png", FakeResponse::png());
    let access = shaman::forge::ForgeAccess::default()
        .for_loopback_fixtures()
        .with_origin("ghe.example.test:8443", api.origin())
        .with_origin("media.ghe.example.test:8443", media.origin())
        .with_origin("pages.ghe.example.test:8443", pages.origin())
        .with_environment([
            ("GH_HOST", "ghe.example.test:8443"),
            ("GH_ENTERPRISE_TOKEN", TOKEN),
        ])
        .with_gh_program(super::fixture::missing_gh())
        .with_timings(super::fixture::quick());
    let started = Started::new("forge-media-enterprise-port", access).await;
    let named = started
        .ask(
            Method::PUT,
            "/v1/forge/hosts/ghe.example.test:8443",
            Some(serde_json::json!({})),
        )
        .await;
    assert_eq!(named.status(), StatusCode::OK);
    let media_of = |url: &'static str| {
        let descriptor = started.server.descriptor().clone();
        async move {
            crate::support::loopback_client()
                .get(format!("{}/v1/forge/media", descriptor.base_url))
                .bearer_auth(&descriptor.token)
                .query(&[("url", url)])
                .send()
                .await
                .unwrap()
        }
    };
    let answer = media_of("https://media.ghe.example.test:8443/user/1/files/a.png").await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.bytes().await.unwrap().as_ref(), PNG);
    assert_eq!(media.authorizations(), [Some(format!("Bearer {TOKEN}"))]);
    for refused in [
        "https://pages.ghe.example.test:8443/a.png",
        "https://media.ghe.example.test/user/1/files/a.png",
        "https://media.ghe.example.test:9443/user/1/files/a.png",
        "https://evil.media.ghe.example.test:8443/a.png",
    ] {
        assert_eq!(
            media_of(refused).await.status(),
            StatusCode::BAD_REQUEST,
            "{refused}"
        );
    }
    assert!(pages.requests().is_empty());
    started.shutdown().await;
}
