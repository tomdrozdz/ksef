use super::auth::{AuthRefreshResponse, AuthToken};
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use openssl::hash::MessageDigest;
use openssl::pkey::PKey;
use openssl::x509::X509;
use std::io::{Read, Write};
use std::net::TcpListener;

fn test_client(address: std::net::SocketAddr, nip: &str) -> KsefClient {
    let mut client = KsefClient::new(
        reqwest::Client::new(),
        nip.into(),
        PathBuf::new(),
        PathBuf::new(),
        String::new(),
    );
    Arc::get_mut(&mut client.inner).unwrap().base_url = format!("http://{address}");

    client
}

#[test]
fn clones_share_the_certificate_loaded_after_cloning() {
    let client = KsefClient::new(
        reqwest::Client::new(),
        "test".into(),
        PathBuf::new(),
        PathBuf::new(),
        String::new(),
    );
    let downloader = client.clone();

    client
        .inner
        .certificate
        .set(b"test certificate".to_vec())
        .unwrap();

    assert_eq!(downloader.certificate_bytes().unwrap(), b"test certificate");
}

#[tokio::test]
async fn downloads_and_decrypts_export_package() {
    use openssl::{
        asn1::Asn1Time,
        encrypt::Decrypter,
        rsa::{Padding, Rsa},
        symm::{Cipher, encrypt},
        x509::X509NameBuilder,
    };
    use std::io::Cursor;

    let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
    let mut name = X509NameBuilder::new().unwrap();
    name.append_entry_by_text("CN", "test").unwrap();
    let name = name.build();
    let mut cert = X509::builder().unwrap();
    cert.set_version(2).unwrap();
    cert.set_subject_name(&name).unwrap();
    cert.set_issuer_name(&name).unwrap();
    cert.set_pubkey(&key).unwrap();
    cert.set_not_before(&Asn1Time::days_from_now(0).unwrap())
        .unwrap();
    cert.set_not_after(&Asn1Time::days_from_now(1).unwrap())
        .unwrap();
    cert.sign(&key, MessageDigest::sha256()).unwrap();
    let cert = BASE64.encode(cert.build().to_der().unwrap());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut ciphertext = Vec::new();

        for step in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();

            let mut request = Vec::new();
            let mut buffer = [0; 4096];

            let headers_end = loop {
                let n = stream.read(&mut buffer).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buffer[..n]);

                if let Some(i) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };

            let headers = String::from_utf8_lossy(&request[..headers_end]).to_lowercase();
            let len: usize = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .map_or(0, |v| v.trim().parse().unwrap());

            while request.len() - headers_end < len {
                let n = stream.read(&mut buffer).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buffer[..n]);
            }

            let body = match step {
                0 => {
                    assert!(headers.starts_with("get /security/public-key-certificates "));
                    serde_json::json!([{
                        "certificate": cert,
                        "publicKeyId": "test-key",
                        "validFrom": "2020-01-01T00:00:00Z",
                        "validTo": "2099-01-01T00:00:00Z",
                        "usage": ["SymmetricKeyEncryption"]
                    }])
                    .to_string()
                    .into_bytes()
                }
                1 => {
                    assert!(headers.starts_with("post /invoices/exports "));
                    let body: serde_json::Value =
                        serde_json::from_slice(&request[headers_end..]).unwrap();

                    assert_eq!(body["filters"]["subjectType"], "Subject1");
                    assert_eq!(body["encryption"]["publicKeyId"], "test-key");
                    let wrapped = BASE64
                        .decode(
                            body["encryption"]["encryptedSymmetricKey"]
                                .as_str()
                                .unwrap(),
                        )
                        .unwrap();
                    let iv = BASE64
                        .decode(body["encryption"]["initializationVector"].as_str().unwrap())
                        .unwrap();
                    let mut decryptor = Decrypter::new(&key).unwrap();
                    decryptor.set_rsa_padding(Padding::PKCS1_OAEP).unwrap();
                    decryptor.set_rsa_oaep_md(MessageDigest::sha256()).unwrap();
                    decryptor.set_rsa_mgf1_md(MessageDigest::sha256()).unwrap();
                    let mut aes = vec![0; decryptor.decrypt_len(&wrapped).unwrap()];
                    let n = decryptor.decrypt(&wrapped, &mut aes).unwrap();
                    aes.truncate(n);
                    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));

                    for i in 0..17 {
                        zip.start_file(
                            format!("123-{i}.xml"),
                            zip::write::SimpleFileOptions::default(),
                        )
                        .unwrap();
                        zip.write_all(b"<Invoice />").unwrap();
                    }
                    let data = zip.finish().unwrap().into_inner();
                    ciphertext = encrypt(Cipher::aes_256_cbc(), &aes, Some(&iv), &data).unwrap();
                    br#"{"referenceNumber":"ref"}"#.to_vec()
                }
                2 => {
                    assert!(headers.starts_with("get /invoices/exports/ref "));
                    serde_json::json!({"status":{"code":200},"package":{"isTruncated":false,"parts":[{"ordinalNumber":1,"method":"GET","url":format!("http://{address}/part")}]}}).to_string().into_bytes()
                }
                _ => {
                    assert!(headers.starts_with("get /part "));
                    assert!(!headers.contains("authorization:"));
                    ciphertext.clone()
                }
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    let client = test_client(address, "123");
    *client.inner.tokens.try_lock().unwrap() = Some(AuthRedeemResponse {
        access_token: AuthToken {
            token: "access".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
        refresh_token: AuthToken {
            token: "refresh".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
    });
    let now = chrono::Utc::now();
    let directory = std::env::temp_dir().join(format!("ksef-bulk-test-{}", std::process::id()));
    let cache = crate::invoice_cache::InvoiceCache::new(&directory, "123").unwrap();
    let invoices: Vec<InvoiceMetadata> = (0..18)
        .map(|i| {
            serde_json::from_value(serde_json::json!({
                "ksefNumber": format!("123-{i}"),
                "permanentStorageDate": now,
                "issueDate": now.date_naive()
            }))
            .unwrap()
        })
        .collect();
    // One cached file must not force individual requests for the remaining 17.
    let sales = cache
        .invoice_directory(&invoices[17], InvoiceSubject::Sales)
        .unwrap();
    std::fs::create_dir_all(&sales).unwrap();
    let cached = sales.join("123-17.xml");
    std::fs::write(&cached, "<Cached />").unwrap();

    cache
        .cache_xml_batch(
            &client,
            InvoiceSubject::Sales,
            now - chrono::Duration::days(1),
            now,
            "PermanentStorage",
            &invoices,
        )
        .await
        .unwrap();

    assert_eq!(std::fs::read_to_string(cached).unwrap(), "<Cached />");
    assert_eq!(cache.xml(&client, "123-0").await.unwrap(), "<Invoice />");

    std::fs::remove_dir_all(directory).unwrap();
    server.join().unwrap();
}

#[test]
fn invoice_metadata_preserves_details() {
    let details = r#"{
            "ksefNumber": "123-abc",
            "permanentStorageDate": "2026-01-01T00:00:00Z",
            "invoiceNumber": "FV/1",
            "seller": {"nip": "1234567890", "name": "Seller"},
            "buyer": {"name": "Buyer", "identifier": {"type": "Nip", "value": "9876543210"}},
            "netAmount": 100.0,
            "vatAmount": 23.0,
            "grossAmount": 123.0,
            "currency": "PLN",
            "invoiceType": "Vat"
        }"#;
    let invoice: InvoiceMetadata = serde_json::from_str(details).unwrap();
    let cached: InvoiceMetadata =
        serde_json::from_slice(&serde_json::to_vec(&invoice).unwrap()).unwrap();

    assert_eq!(cached.seller.unwrap().name.as_deref(), Some("Seller"));
    assert_eq!(
        cached.buyer.unwrap().identifier.unwrap().value.as_deref(),
        Some("9876543210")
    );
    assert_eq!(cached.net_amount, Some(100.0));
}

#[tokio::test]
async fn cache_rebuild_reuses_downloaded_xml() {
    use crate::invoice_cache::InvoiceCache;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for step in 0..5 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            let headers_end = loop {
                let length = stream.read(&mut buffer).unwrap();
                assert_ne!(length, 0);
                request.extend_from_slice(&buffer[..length]);

                if let Some(position) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                    break position + 4;
                }
            };
            let headers = String::from_utf8_lossy(&request[..headers_end]).to_lowercase();
            let body = if step == 1 {
                assert!(headers.starts_with("get /invoices/ksef/123-abc "));
                "<Invoice />".to_string()
            } else {
                assert!(headers.starts_with("post /invoices/query/metadata?"));
                let length: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();

                while request.len() - headers_end < length {
                    let count = stream.read(&mut buffer).unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&buffer[..count]);
                }
                let filters: serde_json::Value =
                    serde_json::from_slice(&request[headers_end..]).unwrap();

                assert_eq!(filters["dateRange"]["dateType"], "Issue");
                let invoices = if step == 0 || step == 3 {
                    r#"[{"ksefNumber":"123-abc","permanentStorageDate":"2026-01-01T12:00:00Z","issueDate":"2026-01-01"}]"#
                } else {
                    "[]"
                };
                format!(
                    r#"{{"hasMore":false,"isTruncated":false,"permanentStorageHwmDate":"2026-01-02T00:00:00Z","invoices":{invoices}}}"#
                )
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
    });

    let client = test_client(address, "123");
    *client.inner.tokens.try_lock().unwrap() = Some(AuthRedeemResponse {
        access_token: AuthToken {
            token: "access".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
        refresh_token: AuthToken {
            token: "refresh".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
    });
    let directory = std::env::temp_dir().join(format!("ksef-sync-test-{}", std::process::id()));
    let cache = InvoiceCache::new(&directory, "123").unwrap();
    let from = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .to_utc();
    let to = chrono::DateTime::parse_from_rfc3339("2026-01-03T00:00:00Z")
        .unwrap()
        .to_utc();

    cache.sync(&client, from, to).await.unwrap();

    assert_eq!(cache.search(from, to).unwrap().len(), 1);
    std::fs::remove_file(directory.join("invoices/123/cache.sqlite")).unwrap();
    let cache = InvoiceCache::new(&directory, "123").unwrap();
    cache.sync(&client, from, to).await.unwrap();

    assert_eq!(cache.search(from, to).unwrap().len(), 1);
    assert_eq!(cache.xml(&client, "123-abc").await.unwrap(), "<Invoice />");

    server.join().unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn concurrent_requests_for_the_same_xml_share_one_download() {
    use crate::invoice_cache::InvoiceCache;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let count = stream.read(&mut request).unwrap();

        assert!(
            String::from_utf8_lossy(&request[..count]).starts_with("GET /invoices/ksef/123-abc ")
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
        let body = "<Invoice />";
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let directory =
        std::env::temp_dir().join(format!("ksef-concurrent-xml-test-{}", std::process::id()));
    let cache = InvoiceCache::new(&directory, "123").unwrap();
    let invoice = serde_json::json!({
        "ksefNumber": "123-abc",
        "issueDate": "2026-01-01",
        "permanentStorageDate": "2026-01-01T10:00:00Z"
    });
    let db = rusqlite::Connection::open(directory.join("invoices/123/cache.sqlite")).unwrap();
    db.execute(
        "INSERT INTO invoices(role, number, issue_date, data) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params!["sales", "123-abc", "2026-01-01", invoice.to_string()],
    )
    .unwrap();
    drop(db);
    let client = test_client(address, "123");
    *client.inner.tokens.try_lock().unwrap() = Some(AuthRedeemResponse {
        access_token: AuthToken {
            token: "access".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
        refresh_token: AuthToken {
            token: "refresh".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
    });
    let (first, second) =
        tokio::join!(cache.xml(&client, "123-abc"), cache.xml(&client, "123-abc"));

    assert_eq!(first.unwrap(), "<Invoice />");
    assert_eq!(second.unwrap(), "<Invoice />");
    server.join().unwrap();

    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn different_missing_xml_invoices_are_downloaded_concurrently() {
    use crate::invoice_cache::InvoiceCache;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut connections = Vec::new();

        while connections.len() < 2 && std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((stream, _)) => connections.push(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("Could not accept request: {error}"),
            }
        }

        assert_eq!(connections.len(), 2, "downloads did not run concurrently");
        for mut stream in connections {
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = [0; 4096];
            let count = stream.read(&mut request).unwrap();

            assert!(String::from_utf8_lossy(&request[..count]).starts_with("GET /invoices/ksef/"));
            let body = "<Invoice />";
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let directory =
        std::env::temp_dir().join(format!("ksef-parallel-xml-test-{}", std::process::id()));
    let cache = InvoiceCache::new(&directory, "123").unwrap();
    let client = test_client(address, "123");
    *client.inner.tokens.try_lock().unwrap() = Some(AuthRedeemResponse {
        access_token: AuthToken {
            token: "access".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
        refresh_token: AuthToken {
            token: "refresh".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
    });
    let invoices: Vec<InvoiceMetadata> = ["123-a", "123-b"]
        .into_iter()
        .map(|number| {
            serde_json::from_value(serde_json::json!({
                "ksefNumber": number,
                "issueDate": "2026-01-01",
                "permanentStorageDate": "2026-01-01T10:00:00Z"
            }))
            .unwrap()
        })
        .collect();
    let now = chrono::Utc::now();
    cache
        .cache_xml_batch(
            &client,
            InvoiceSubject::Sales,
            now - chrono::Duration::days(1),
            now,
            "Issue",
            &invoices,
        )
        .await
        .unwrap();

    for number in ["123-a", "123-b"] {
        assert_eq!(
            std::fs::read_to_string(
                directory.join(format!("invoices/123/2026/01/sales/{number}.xml"))
            )
            .unwrap(),
            "<Invoice />"
        );
    }

    server.join().unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn token_validity_includes_a_safety_margin() {
    let token = |seconds| AuthToken {
        token: "token".into(),
        valid_until: chrono::Utc::now() + chrono::Duration::seconds(seconds),
    };

    assert!(token(60).is_valid());
    assert!(!token(20).is_valid());
    assert!(!token(-60).is_valid());
}

#[test]
fn parses_refresh_response_timestamp() {
    let response: AuthRefreshResponse = serde_json::from_str(
        r#"{"accessToken":{"token":"new","validUntil":"2030-01-01T01:00:00+01:00"}}"#,
    )
    .unwrap();

    assert_eq!(response.access_token.token, "new");
    assert_eq!(
        response.access_token.valid_until.to_rfc3339(),
        "2030-01-01T00:00:00+00:00"
    );
}

#[test]
fn token_service_tracks_certificate_contents_at_the_same_path() {
    let path = std::env::temp_dir().join(format!("ksef-cert-{}.pem", std::process::id()));
    let client = || {
        KsefClient::new(
            reqwest::Client::new(),
            "test".into(),
            path.clone(),
            PathBuf::new(),
            String::new(),
        )
    };
    std::fs::write(&path, b"first").unwrap();
    let first = client();
    let access = first.token_service("access").unwrap();
    let refresh = first.token_service("refresh").unwrap();

    assert_ne!(access, refresh);
    assert_eq!(access, client().token_service("access").unwrap());

    std::fs::write(&path, b"second").unwrap();
    let second = client();

    assert_ne!(access, second.token_service("access").unwrap());
    assert_ne!(refresh, second.token_service("refresh").unwrap());
    assert_eq!(first.certificate_bytes().unwrap(), b"first");
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn refreshes_an_expired_access_token_and_reuses_the_result() {
    keyring::set_default_credential_builder(keyring::mock::default_credential_builder());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();

        let mut request = Vec::new();
        let mut buffer = [0; 1024];

        while !request.ends_with(b"\r\n\r\n") {
            let length = stream.read(&mut buffer).unwrap();
            assert_ne!(length, 0);
            request.extend_from_slice(&buffer[..length]);
        }

        let request = String::from_utf8_lossy(&request).to_lowercase();

        assert!(request.starts_with("post /auth/token/refresh "));
        assert!(request.contains("authorization: bearer refresh-secret"));

        let expiry = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let body = format!(r#"{{"accessToken":{{"token":"new-access","validUntil":"{expiry}"}}}}"#);
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
    });

    let client = test_client(address, "test");
    *client.inner.tokens.try_lock().unwrap() = Some(AuthRedeemResponse {
        access_token: AuthToken {
            token: "expired".into(),
            valid_until: chrono::Utc::now() - chrono::Duration::minutes(1),
        },
        refresh_token: AuthToken {
            token: "refresh-secret".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
    });

    client
        .inner
        .certificate
        .set(b"test certificate".to_vec())
        .unwrap();

    let downloader = client.clone();
    let (first, second) = tokio::join!(client.access_token(), downloader.access_token());
    assert_eq!(first.unwrap(), "new-access");
    assert_eq!(second.unwrap(), "new-access");
    assert_eq!(
        client
            .inner
            .tokens
            .lock()
            .await
            .as_ref()
            .unwrap()
            .refresh_token
            .token,
        "refresh-secret"
    );

    server.join().unwrap();
}

#[tokio::test]
async fn rejected_refresh_token_starts_authentication_again() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for (path, status) in [
            ("/auth/token/refresh", "401 Unauthorized"),
            ("/auth/challenge", "500 Internal Server Error"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();

            let mut request = Vec::new();
            let mut buffer = [0; 1024];

            while !request.ends_with(b"\r\n\r\n") {
                let length = stream.read(&mut buffer).unwrap();
                assert_ne!(length, 0);
                request.extend_from_slice(&buffer[..length]);
            }

            assert!(String::from_utf8_lossy(&request).starts_with(&format!("POST {path} ")));
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        }
    });

    let client = test_client(address, "test");
    *client.inner.tokens.try_lock().unwrap() = Some(AuthRedeemResponse {
        access_token: AuthToken {
            token: "expired".into(),
            valid_until: chrono::Utc::now() - chrono::Duration::minutes(1),
        },
        refresh_token: AuthToken {
            token: "rejected".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
    });

    assert!(client.access_token().await.is_err());
    assert!(client.inner.tokens.lock().await.is_none());
    server.join().unwrap();
}

#[tokio::test]
async fn queries_invoice_metadata_and_downloads_xml() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for (method, path, body) in [
            (
                "POST",
                "/invoices/query/metadata?sortOrder=Asc&pageSize=250&pageOffset=1",
                r#"{"hasMore":false,"isTruncated":false,"invoices":[{"ksefNumber":"123-abc","permanentStorageDate":"2026-01-01T00:00:00Z"}]}"#,
            ),
            ("GET", "/invoices/ksef/123-abc", "<Invoice />"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();

            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            let headers_end = loop {
                let length = stream.read(&mut buffer).unwrap();
                assert_ne!(length, 0);
                request.extend_from_slice(&buffer[..length]);

                if let Some(position) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                    break position + 4;
                }
            };

            let headers = String::from_utf8_lossy(&request[..headers_end]).to_lowercase();
            assert!(headers.starts_with(&format!(
                "{} {} ",
                method.to_lowercase(),
                path.to_lowercase()
            )));
            assert!(headers.contains("authorization: bearer access-secret"));

            if method == "POST" {
                let content_length: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();

                while request.len() - headers_end < content_length {
                    let length = stream.read(&mut buffer).unwrap();
                    assert_ne!(length, 0);
                    request.extend_from_slice(&buffer[..length]);
                }

                let filters: serde_json::Value =
                    serde_json::from_slice(&request[headers_end..]).unwrap();

                assert_eq!(filters["subjectType"], "Subject2");
                assert_eq!(filters["dateRange"]["dateType"], "PermanentStorage");
            }

            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
    });

    let client = test_client(address, "test");
    *client.inner.tokens.try_lock().unwrap() = Some(AuthRedeemResponse {
        access_token: AuthToken {
            token: "access-secret".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
        refresh_token: AuthToken {
            token: "refresh-secret".into(),
            valid_until: chrono::Utc::now() + chrono::Duration::hours(1),
        },
    });

    let now = chrono::Utc::now();
    let page = client
        .query_metadata(
            InvoiceSubject::Purchases,
            now - chrono::Duration::days(30),
            now,
            1,
            "PermanentStorage",
        )
        .await
        .unwrap();

    assert!(!page.has_more);
    assert!(!page.is_truncated);
    assert_eq!(page.invoices[0].ksef_number, "123-abc");
    assert_eq!(
        client
            .invoice_xml(&page.invoices[0].ksef_number)
            .await
            .unwrap(),
        "<Invoice />"
    );

    server.join().unwrap();
}
