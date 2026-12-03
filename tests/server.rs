//! Test server mode.

use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use cli_test_dir::*;
use reqwest::blocking::{Client, Response};
use reqwest::header::CONTENT_TYPE;
use reqwest::StatusCode;
use serde::Serialize;

#[derive(Serialize)]
struct AddressJson {
    street: &'static str,
    city: Option<&'static str>,
    state: Option<&'static str>,
    zipcode: Option<&'static str>,
}
#[derive(Serialize)]
struct AddressesJson {
    addresses: Vec<AddressJson>,
}

#[test]
#[ignore]
fn server() -> Result<()> {
    let testdir = TestDir::new("geocode-csv", "");

    testdir.create_file(
        "spec.json",
        r#"{
    "gc": {
        "house_number_and_street": [
            "address_1",
            "address_2"
        ],
        "city": "city",
        "state": "state",
        "postcode": "zip_code"
    }
}"#,
    );
    let mut child = testdir
        .cmd()
        .arg("--geocoder=libpostal")
        .arg("--spec=spec.json")
        .arg("server")
        .spawn()
        .context("server failed to start")?;

    // Call our helper to actually make the HTTP request, clean up our webserver
    // (always!), and check to see if `result` was an error.
    let result = server_helper();
    if let Err(err) = child.kill() {
        eprintln!("could not stop web server: {}", err);
    }
    let response = result?;

    // Receive CSV and check that it contains the correct content.
    if !response.status().is_success() {
        let status = response.status();
        let body = match response.text() {
            Ok(body) => body,
            Err(err) => err.to_string(),
        };
        panic!("error status from server: {:?}\nbody: {}", status, body);
    }
    let output = response.text().context("couldn't get response body")?;

    eprintln!("output from request:\n{}", output);
    assert!(output.contains("road"));
    assert!(output.contains("w 34th st"));
    Ok(())
}

/// Helper function for `server` test, so that test can clean up the actual
/// server process. This must _not_ use `assert!` or other functions that panic,
/// or we won't clean up.
fn server_helper() -> Result<Response> {
    // Create an HTTP client.
    let client = Client::new();

    // Addresses to geocode.
    let addresses = AddressesJson {
        addresses: vec![
            AddressJson {
                street: "20 W 34th St",
                city: Some("New York"),
                state: Some("NY"),
                zipcode: Some("10118"),
            },
            AddressJson {
                street: "1224 S 760 W",
                city: Some("Provo"),
                state: Some("UT"),
                zipcode: None,
            },
        ],
    };

    post_addresses_once_server_starts(&client, 8787, &addresses)
}

/// POST `addresses` to a server on `port`.
fn post_addresses(
    client: &Client,
    port: u16,
    addresses: &AddressesJson,
) -> Result<Response> {
    client
        .post(format!("http://localhost:{}/geocode", port))
        .header(CONTENT_TYPE, "application/json")
        .json(addresses)
        .send()
        .context("HTTP request failed")
}

/// POST `addresses` to a server on `port` that may still be starting. In
/// server mode we prime libpostal before binding the listener, which can take
/// 5-10 seconds, so we give the server plenty of time to start accepting
/// connections.
fn post_addresses_once_server_starts(
    client: &Client,
    port: u16,
    addresses: &AddressesJson,
) -> Result<Response> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match post_addresses(client, port, addresses) {
            Ok(res) => break Ok(res),
            Err(err) if Instant::now() < deadline => {
                eprintln!("request failed; retrying: {:?}", err);
                sleep(Duration::from_millis(100));
            }
            Err(err) => return Err(err).context("http request timed out with error"),
        }
    }
}

/// A server sees requests that arrive many seconds apart, unlike a CSV
/// pipeline, which reads the cache continuously. The BigTable cache has to
/// answer every one of them.
#[test]
#[ignore]
fn server_reads_bigtable_cache_when_requests_arrive_seconds_apart() -> Result<()> {
    let testdir = TestDir::new("geocode-csv", "server_sparse_requests");
    let bigtable_cache_url = std::env::var("BIGTABLE_CACHE_URL")
        .expect("BIGTABLE_CACHE_URL environment variable must be set");

    testdir.create_file(
        "spec.json",
        r#"{
    "gc": {
        "house_number_and_street": "address_1",
        "city": "city",
        "state": "state",
        "postcode": "zip_code"
    }
}"#,
    );
    let mut child = testdir
        .cmd()
        .arg("--geocoder=smarty")
        .arg(format!("--cache={}", bigtable_cache_url))
        // Only the cache read is under test, so don't pay to geocode misses.
        .arg("--cache-hits-only")
        .arg("--spec=spec.json")
        .arg("server")
        .arg("--listen-address=127.0.0.1:8788")
        .spawn()
        .context("server failed to start")?;

    let result = requests_seconds_apart_helper();
    if let Err(err) = child.kill() {
        eprintln!("could not stop web server: {}", err);
    }

    for (status, body) in result? {
        assert!(status.is_success(), "error status {:?}: {}", status, body);
    }
    Ok(())
}

/// Helper function for
/// `server_reads_bigtable_cache_when_requests_arrive_seconds_apart`, so that
/// test can clean up the actual server process. This must _not_ use `assert!`
/// or other functions that panic, or we won't clean up.
fn requests_seconds_apart_helper() -> Result<Vec<(StatusCode, String)>> {
    let client = Client::new();
    let addresses = AddressesJson {
        addresses: vec![AddressJson {
            street: "20 W 34th St",
            city: Some("New York"),
            state: Some("NY"),
            zipcode: Some("10118"),
        }],
    };

    let mut responses = vec![];
    let first = post_addresses_once_server_starts(&client, 8788, &addresses)?;
    responses.push((first.status(), first.text()?));
    for _ in 0..3 {
        sleep(Duration::from_secs(10));
        let response = post_addresses(&client, 8788, &addresses)?;
        responses.push((response.status(), response.text()?));
    }
    Ok(responses)
}
