//! Support for using BigTable as a key/value store.

use std::{
    borrow::Cow,
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{format_err, Context};
use async_trait::async_trait;
use bigtable_rs::bigtable::{self, BigTable as BigTableClient, BigTableConnection};
use gcp_auth::TokenProvider;
use google_cloud_auth::credentials::{
    AccessTokenCredentials, Builder as ApplicationDefaultCredentialsBuilder,
};
use googleapis_tonic_google_bigtable_v2::google::bigtable::v2::{
    mutate_rows_request::Entry,
    mutation::{self, SetCell},
    row_filter::{Chain, Filter},
    MutateRowsRequest, Mutation, ReadRowsRequest, RowFilter, RowSet,
};
use metrics::{counter, describe_histogram, histogram, Unit};
use tracing::{debug, instrument, trace};
use url::Url;

use crate::Result;

use super::{CachedValue, KeyValueStore, PipelinedGet, PipelinedSet};

const GEOCODE_CSV_FAMILY_NAME: &str = "geocode_csv";
const GEOCODE_CSV_COLUMN_NAME: &[u8] = b"v";
const BIGTABLE_DATA_SCOPE: &str = "https://www.googleapis.com/auth/bigtable.data";

/// Where Application Default Credentials will be loaded from.
#[derive(Debug)]
enum ApplicationDefaultCredentialSource {
    GoogleApplicationCredentials {
        path: PathBuf,
        credential_type: Option<String>,
    },
    WellKnownApplicationDefault {
        path: PathBuf,
        credential_type: Option<String>,
    },
    MetadataServer,
}

impl ApplicationDefaultCredentialSource {
    fn detect() -> Self {
        if let Some(path) = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS") {
            let path = PathBuf::from(path);
            return Self::GoogleApplicationCredentials {
                credential_type: Self::json_type_field(&path),
                path,
            };
        }
        if let Some(path) = Self::well_known_adc_path() {
            if path.is_file() {
                return Self::WellKnownApplicationDefault {
                    credential_type: Self::json_type_field(&path),
                    path,
                };
            }
        }
        Self::MetadataServer
    }

    fn log(&self) {
        match self {
            Self::GoogleApplicationCredentials {
                path,
                credential_type,
            } => match credential_type {
                Some(credential_type) => {
                    debug!(
                        path = %path.display(),
                        credential_type = %credential_type,
                        "using GOOGLE_APPLICATION_CREDENTIALS"
                    );
                }
                None => {
                    debug!(
                        path = %path.display(),
                        "using GOOGLE_APPLICATION_CREDENTIALS"
                    );
                }
            },
            Self::WellKnownApplicationDefault {
                path,
                credential_type,
            } => match credential_type {
                Some(credential_type) => {
                    debug!(
                        path = %path.display(),
                        credential_type = %credential_type,
                        "using well-known application-default credentials"
                    );
                }
                None => {
                    debug!(
                        path = %path.display(),
                        "using well-known application-default credentials"
                    );
                }
            },
            Self::MetadataServer => {
                debug!(
                    "using GCE/GKE metadata server for application-default credentials"
                );
            }
        }
    }

    fn json_type_field(path: &Path) -> Option<String> {
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
        json.get("type")?.as_str().map(str::to_owned)
    }

    fn well_known_adc_path() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("APPDATA").map(|root| {
                PathBuf::from(root).join("gcloud/application_default_credentials.json")
            })
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::env::var_os("HOME").map(|root| {
                PathBuf::from(root)
                    .join(".config/gcloud/application_default_credentials.json")
            })
        }
    }
}

/// `google-cloud-auth` credentials exposed as the `gcp_auth::TokenProvider`
/// `bigtable_rs` expects.
#[derive(Debug)]
struct GoogleCloudAuthTokenProvider {
    credentials: AccessTokenCredentials,
    project_id: Arc<str>,
}

impl GoogleCloudAuthTokenProvider {
    fn from_application_default_credentials(project_id: &str) -> Result<Self> {
        ApplicationDefaultCredentialSource::detect().log();
        Ok(Self {
            credentials: ApplicationDefaultCredentialsBuilder::default()
                .with_scopes([BIGTABLE_DATA_SCOPE])
                .build_access_token_credentials()
                .context("failed to load Google Application Default Credentials")?,
            project_id: Arc::from(project_id),
        })
    }
}

#[async_trait]
impl TokenProvider for GoogleCloudAuthTokenProvider {
    async fn token(
        &self,
        _scopes: &[&str],
    ) -> std::result::Result<Arc<gcp_auth::Token>, gcp_auth::Error> {
        // gcp_auth::Token has no public constructor; it only implements Deserialize.
        serde_json::from_value(serde_json::json!({
            "access_token": self
                .credentials
                .access_token()
                .await
                .map_err(|err| {
                    gcp_auth::Error::Other(
                        "failed to get Google Cloud access token",
                        Box::new(err),
                    )
                })?
                .token,
            "expires_in": 3600,
        }))
        .map(Arc::new)
        .map_err(|err| {
            gcp_auth::Error::Json("failed to construct gcp_auth token", err)
        })
    }

    async fn project_id(&self) -> std::result::Result<Arc<str>, gcp_auth::Error> {
        Ok(self.project_id.clone())
    }
}

/// BigTable configuration information.
struct BigTableConfig {
    project_id: String,
    instance_id: String,
    table_name: String,
}

impl BigTableConfig {
    /// Parse our own fake "bigtable:" URL schema into configuration information.
    fn from_url(url: &Url) -> Result<BigTableConfig> {
        if url.scheme() == "bigtable" {
            let domain = url.host_str();
            if let Some(domain) = domain {
                if let Some(segments) = url.path_segments() {
                    let segments = segments.collect::<Vec<_>>();
                    if segments.len() == 2 {
                        // We have a valid "URL"! (Not really, because the
                        // "bigtable" scheme doesn't exist.
                        return Ok(BigTableConfig {
                            project_id: domain.to_owned(),
                            instance_id: segments[0].to_owned(),
                            table_name: segments[1].to_owned(),
                        });
                    }
                }
            }
        }

        Err(format_err!(
            "expected bigtable:// URL, found {:?}",
            url.scheme()
        ))
    }
}

#[test]
fn bigtable_config_from_url() {
    let examples = &[(
        "bigtable://project-123/instance-456/table-789",
        "project-123",
        "instance-456",
        "table-789",
    )];

    for (url, project_id, instance_id, table_id) in examples.iter() {
        let url = Url::parse(url).unwrap();
        let config = BigTableConfig::from_url(&url).unwrap();
        assert_eq!(config.project_id, *project_id);
        assert_eq!(config.instance_id, *instance_id);
        assert_eq!(config.table_name, *table_id);
    }
}

pub struct BigTable {
    /// Our BigTable gRPC connection pool.
    connection: BigTableConnection,

    /// The table in which we're storing our keys.
    table_name: String,

    /// The prefix to use for our keys.
    key_prefix: String,
}

impl BigTable {
    /// Get a BigTable client.
    fn client(&self) -> BigTableClient {
        self.connection.client()
    }
}

impl KeyValueStore for BigTable {
    fn new_pipelined_get<'store>(
        &'store self,
    ) -> Box<dyn PipelinedGet<'store> + 'store> {
        Box::new(BigTablePipelinedGet {
            bigtable: self,
            row_keys: vec![],
        })
    }

    fn new_pipelined_set<'store>(
        &'store self,
    ) -> Box<dyn PipelinedSet<'store> + 'store> {
        Box::new(BigTablePipelinedSet {
            bigtable: self,
            entries: vec![],
        })
    }

    fn key_prefix(&self) -> &str {
        &self.key_prefix
    }
}

impl BigTable {
    /// Create a new key/value store client that holds `connection_count`
    /// connections to BigTable.
    ///
    /// More than one connection only works for a caller that reads the cache
    /// continuously. A pooled connection only makes progress on connecting
    /// while a request is being dispatched. When requests arrive seconds
    /// apart, Google closes the stalled TLS handshake, and the next request
    /// routed to that connection fails with "tls handshake eof".
    #[instrument(level = "debug", skip_all)]
    pub async fn new(
        url: Url,
        key_prefix: String,
        connection_count: usize,
    ) -> Result<Self> {
        describe_histogram!(
            "geocodecsv.bigtable.get_request.duration_seconds",
            Unit::Seconds,
            "Time required for BigTable read_rows requests"
        );
        describe_histogram!(
            "geocodecsv.bigtable.set_request.duration_seconds",
            Unit::Seconds,
            "Time required for BigTable MutateRows requests"
        );
        let config = BigTableConfig::from_url(&url)?;
        let timeout = Some(Duration::from_secs(60));
        let connection = match std::env::var("BIGTABLE_EMULATOR_HOST") {
            Ok(emulator_endpoint) => BigTableConnection::new_with_emulator(
                emulator_endpoint.as_str(),
                &config.project_id,
                &config.instance_id,
                /* read_only */ false,
                connection_count,
                timeout,
            ),
            Err(_) => BigTableConnection::new_with_token_provider(
                &config.project_id,
                &config.instance_id,
                /* read_only */ false,
                connection_count,
                timeout,
                Arc::new(
                    GoogleCloudAuthTokenProvider::from_application_default_credentials(
                        &config.project_id,
                    )?,
                ),
            ),
        }
        .context("could not connect to BigTable")?;

        Ok(BigTable {
            connection,
            table_name: config.table_name,
            key_prefix,
        })
    }
}

/// A batched GET request.
struct BigTablePipelinedGet<'store> {
    bigtable: &'store BigTable,
    row_keys: Vec<Vec<u8>>,
}

/// A series of "get" requests that we'll send in a single batch.
#[async_trait]
impl<'store> PipelinedGet<'store> for BigTablePipelinedGet<'store> {
    fn add_get(&mut self, key: String) {
        trace!("bigtable: reading {}", key);
        self.row_keys.push(key.into_bytes());
    }

    #[instrument(name = "PipelinedGet::execute", level = "trace", skip_all, fields(row_keys.len = self.row_keys.len()))]
    async fn execute(&self) -> Result<Vec<Option<CachedValue>>> {
        let start = Instant::now();

        // The current time, used to compute each entry's age once per batch.
        let now_micros = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros() as i64;

        // Build and run our query.
        let mut client = self.bigtable.client();
        let request = ReadRowsRequest {
            table_name: client.get_full_table_name(&self.bigtable.table_name),
            rows: Some(RowSet {
                row_keys: self.row_keys.to_owned(),
                row_ranges: vec![],
            }),
            filter: Some(RowFilter {
                filter: Some(Filter::Chain(Chain {
                    filters: vec![
                        RowFilter {
                            filter: Some(Filter::FamilyNameRegexFilter(
                                GEOCODE_CSV_FAMILY_NAME.to_owned(),
                            )),
                        },
                        RowFilter {
                            filter: Some(Filter::ColumnQualifierRegexFilter(
                                GEOCODE_CSV_COLUMN_NAME.to_vec(),
                            )),
                        },
                        RowFilter {
                            filter: Some(Filter::CellsPerColumnLimitFilter(1)),
                        },
                    ],
                })),
            }),
            ..ReadRowsRequest::default()
        };
        trace!("bigtable request: {:?}", request);
        let response = match client.read_rows(request).await {
            Ok(response) => response,
            Err(err) => {
                let cause = bigtable_error_cause_for_metrics(&err);
                counter!("geocodecsv.selected_errors.count", "component" => "bigtable", "cause" => cause).increment(1);
                return Err(err).context("error checking BigTable for cached values");
            }
        };

        // Check for giant cache entries.
        #[cfg(debug_assertions)]
        {
            use crate::memory_used::MemoryUsed;
            let memory_used = response.memory_used();
            debug_assert!(
                memory_used < 1024 * 1024,
                "BigTable response is using far too much memory: {} bytes",
                memory_used
            );
        }

        histogram!("geocodecsv.bigtable.get_request.duration_seconds")
            .record((Instant::now() - start).as_secs_f64());

        // Build a vec to store our result, and a `HashMap` mapping keys to vec
        // indices. We have to be careful because keys might appear more than
        // once. Ideally our callers wouldn't do that, but if they do, we need
        // to handle it.
        let mut result: Vec<Option<CachedValue>> =
            (0..self.row_keys.len()).map(|_| None).collect();
        let mut row_key_indices = HashMap::<Vec<u8>, Vec<usize>>::new();
        for (idx, row_key) in self.row_keys.iter().enumerate() {
            row_key_indices
                .entry(row_key.clone())
                .or_default()
                .push(idx);
        }

        // Extract the found keys and store them in our result.
        for (key, data) in response {
            for row_cell in data {
                trace!(
                    "bigtable row found: [{:?}:{:?}]={:?} @ {}",
                    row_cell.family_name,
                    String::from_utf8_lossy(&row_cell.qualifier),
                    row_cell.value,
                    row_cell.timestamp_micros,
                );

                // Check to make sure we got the right data.
                if row_cell.family_name != GEOCODE_CSV_FAMILY_NAME {
                    return Err(format_err!(
                        "expected column family name {:?}, found {:?}",
                        GEOCODE_CSV_FAMILY_NAME,
                        row_cell.family_name,
                    ));
                }
                if row_cell.qualifier != GEOCODE_CSV_COLUMN_NAME {
                    return Err(format_err!(
                        "expected qualifier {:?}, found {:?}",
                        GEOCODE_CSV_COLUMN_NAME,
                        row_cell.qualifier,
                    ));
                }

                // Record the entry's age so the cache layer can decide whether
                // it is stale enough to refresh.
                let age = Duration::from_micros(
                    (now_micros - row_cell.timestamp_micros).max(0) as u64,
                );
                let indices = row_key_indices
                    .get(&key)
                    .expect("we should always have a known key");
                for idx in indices {
                    result[*idx] = Some(CachedValue {
                        bytes: row_cell.value.clone(),
                        age: Some(age),
                    });
                }
            }
        }
        Ok(result)
    }
}

/// A batched SET request.
struct BigTablePipelinedSet<'store> {
    bigtable: &'store BigTable,
    entries: Vec<Entry>,
}

/// A series of "set" requests that we'll send in a single batch.
#[async_trait]
impl<'store> PipelinedSet<'store> for BigTablePipelinedSet<'store> {
    fn add_set(&mut self, key: String, value: Vec<u8>) {
        trace!("bigtable: writing {} ({} bytes)", key, value.len());
        self.entries.push(Entry {
            row_key: key.into_bytes(),
            mutations: vec![Mutation {
                mutation: Some(mutation::Mutation::SetCell(SetCell {
                    family_name: GEOCODE_CSV_FAMILY_NAME.to_owned(),
                    column_qualifier: GEOCODE_CSV_COLUMN_NAME.to_owned(),
                    timestamp_micros: -1,
                    value,
                })),
            }],
            idempotency: None,
        })
    }

    #[instrument(name = "PipelinedSet::execute", level = "trace", skip_all, fields(entries.len = self.entries.len()))]
    async fn execute(&self) -> Result<()> {
        let start = Instant::now();

        // Build and run our query.
        let mut client = self.bigtable.client();
        let request = MutateRowsRequest {
            table_name: client.get_full_table_name(&self.bigtable.table_name),
            app_profile_id: "".to_owned(), // Dave says this is what we want.
            authorized_view_name: "".to_owned(),
            entries: self.entries.clone(),
        };
        if let Err(err) = client.mutate_rows(request).await {
            let cause = bigtable_error_cause_for_metrics(&err);
            counter!("geocodecsv.selected_errors.count", "component" => "bigtable", "cause" => cause).increment(1);
            return Err(err).context("error writing cached values to BigTable");
        }

        histogram!("geocodecsv.bigtable.set_request.duration_seconds")
            .record((Instant::now() - start).as_secs_f64());
        Ok(())
    }
}

/// Convert a BigTable error to a "low-arity" string describing what went wrong.
///
/// For reporting with metrics. This does not replace detailed logs, but it
/// should give some quick ideas about what to look for.
fn bigtable_error_cause_for_metrics(err: &bigtable::Error) -> Cow<'static, str> {
    match err {
        bigtable::Error::AccessTokenError(_) => Cow::Borrowed("access token"),
        bigtable::Error::CertificateError(_) => Cow::Borrowed("certificate"),
        // `std:io::ErrorKind` is low-arity, and Rust can at least turn it into
        // a `Debug` string.
        bigtable::Error::IoError(err) => Cow::Owned(format!("{:?}", err.kind())),
        bigtable::Error::TransportError(_) => Cow::Borrowed("transport"),
        bigtable::Error::RowNotFound => Cow::Borrowed("row not found"),
        bigtable::Error::RowWriteFailed => Cow::Borrowed("row write failed"),
        bigtable::Error::ObjectNotFound(_) => Cow::Borrowed("object not found"),
        bigtable::Error::ObjectCorrupt(_) => Cow::Borrowed("object corrupt"),
        bigtable::Error::RpcError(_) => Cow::Borrowed("rpc"),
        bigtable::Error::TimeoutError(_) => Cow::Borrowed("timeout"),
        bigtable::Error::ChunkError(_) => Cow::Borrowed("chunk"),
        bigtable::Error::GCPAuthError(_) => Cow::Borrowed("gcp auth"),
        bigtable::Error::MetadataError(_) => Cow::Borrowed("metadata error"),
        bigtable::Error::InvalidArgument(_) => Cow::Borrowed("invalid argument"),
    }
}

#[cfg(test)]
mod application_default_credentials_tests {
    use super::*;
    use scoped_env::ScopedEnv;
    use serial_test::serial;
    use std::io::Write;
    use tempfile::NamedTempFile;

    const SERVICE_ACCOUNT_JSON: &str = r#"{
        "type": "service_account",
        "project_id": "test-project-id",
        "private_key_id": "test-private-key-id",
        "private_key": "-----BEGIN PRIVATE KEY-----\nBLAHBLAHBLAH\n-----END PRIVATE KEY-----\n",
        "client_email": "test-client-email@test-project-id.iam.gserviceaccount.com",
        "client_id": "1234567890",
        "auth_uri": "https://accounts.google.com/o/oauth2/auth",
        "token_uri": "https://oauth2.googleapis.com/token",
        "universe_domain": "googleapis.com"
    }"#;

    const AUTHORIZED_USER_JSON: &str = r#"{
        "type": "authorized_user",
        "client_id": "test-client-id.apps.googleusercontent.com",
        "client_secret": "test-client-secret",
        "refresh_token": "test-refresh-token"
    }"#;

    const IMPERSONATED_SERVICE_ACCOUNT_JSON: &str = r#"{
        "type": "impersonated_service_account",
        "service_account_impersonation_url": "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/test-principal@test-project-id.iam.gserviceaccount.com:generateAccessToken",
        "delegates": [],
        "source_credentials": {
            "type": "authorized_user",
            "client_id": "test-client-id.apps.googleusercontent.com",
            "client_secret": "test-client-secret",
            "refresh_token": "test-refresh-token"
        }
    }"#;

    const EXTERNAL_ACCOUNT_JSON: &str = r#"{
        "type": "external_account",
        "audience": "//iam.googleapis.com/projects/123456789/locations/global/workloadIdentityPools/test-pool/providers/test-provider",
        "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
        "token_url": "https://sts.googleapis.com/v1/token",
        "credential_source": {
            "file": "/tmp/geocode-csv-external-account-subject-token.jwt"
        }
    }"#;

    fn write_fixture(contents: &str) -> NamedTempFile {
        let mut file = NamedTempFile::new().expect("tempfile");
        file.write_all(contents.as_bytes()).expect("write fixture");
        file
    }

    fn token_provider_from_google_application_credentials(
        contents: &str,
    ) -> Result<GoogleCloudAuthTokenProvider> {
        let file = write_fixture(contents);
        let _google_application_credentials = ScopedEnv::set(
            "GOOGLE_APPLICATION_CREDENTIALS",
            file.path().to_str().expect("utf-8 path"),
        );
        GoogleCloudAuthTokenProvider::from_application_default_credentials(
            "test-project",
        )
    }

    fn credentials_debug_name(
        token_provider: &GoogleCloudAuthTokenProvider,
    ) -> String {
        format!("{:?}", token_provider.credentials)
    }

    #[tokio::test]
    #[serial]
    async fn constructs_service_account_from_google_application_credentials() {
        let token_provider =
            token_provider_from_google_application_credentials(SERVICE_ACCOUNT_JSON)
                .expect("service_account credentials should construct");
        let debug = credentials_debug_name(&token_provider);
        assert!(debug.contains("ServiceAccountCredentials"), "{debug}");
    }

    #[tokio::test]
    #[serial]
    async fn constructs_authorized_user_from_google_application_credentials() {
        let token_provider =
            token_provider_from_google_application_credentials(AUTHORIZED_USER_JSON)
                .expect("authorized_user credentials should construct");
        let debug = credentials_debug_name(&token_provider);
        assert!(debug.contains("UserCredentials"), "{debug}");
    }

    #[tokio::test]
    #[serial]
    async fn constructs_impersonated_service_account_from_google_application_credentials(
    ) {
        let token_provider = token_provider_from_google_application_credentials(
            IMPERSONATED_SERVICE_ACCOUNT_JSON,
        )
        .expect("impersonated_service_account credentials should construct");
        let debug = credentials_debug_name(&token_provider);
        assert!(debug.contains("ImpersonatedServiceAccount"), "{debug}");
    }

    #[tokio::test]
    #[serial]
    async fn constructs_external_account_from_google_application_credentials() {
        let token_provider =
            token_provider_from_google_application_credentials(EXTERNAL_ACCOUNT_JSON)
                .expect("external_account credentials should construct");
        let debug = credentials_debug_name(&token_provider);
        assert!(
            debug.contains("FileSourcedCredentials")
                || debug.contains("ExternalAccount"),
            "{debug}"
        );
    }

    #[test]
    #[serial]
    fn malformed_google_application_credentials_is_error() {
        let err = token_provider_from_google_application_credentials("{ not json")
            .expect_err("malformed credentials file should be an error");
        let message = format!("{err:#}");
        assert!(
            message.contains("GOOGLE_APPLICATION_CREDENTIALS")
                || message.contains("parse")
                || message.contains("type")
                || message.contains("expected"),
            "{message}"
        );
    }

    #[test]
    #[serial]
    fn missing_google_application_credentials_file_names_the_path() {
        let missing_path =
            "/tmp/geocode-csv-missing-adc-credentials-do-not-create.json";
        let _google_application_credentials =
            ScopedEnv::set("GOOGLE_APPLICATION_CREDENTIALS", missing_path);
        let err = GoogleCloudAuthTokenProvider::from_application_default_credentials(
            "test-project",
        )
        .expect_err("missing GOOGLE_APPLICATION_CREDENTIALS file should be an error");
        let message = format!("{err:#}");
        assert!(
            message.contains("geocode-csv-missing-adc-credentials-do-not-create.json"),
            "{message}"
        );
    }

    #[test]
    #[serial]
    fn application_default_source_names_google_application_credentials_type() {
        let file = write_fixture(IMPERSONATED_SERVICE_ACCOUNT_JSON);
        let _google_application_credentials = ScopedEnv::set(
            "GOOGLE_APPLICATION_CREDENTIALS",
            file.path().to_str().expect("utf-8 path"),
        );
        match ApplicationDefaultCredentialSource::detect() {
            ApplicationDefaultCredentialSource::GoogleApplicationCredentials {
                path,
                credential_type,
            } => {
                assert_eq!(path, file.path());
                assert_eq!(
                    credential_type.as_deref(),
                    Some("impersonated_service_account")
                );
            }
            other => panic!("unexpected source: {other:?}"),
        }
    }

    #[test]
    #[serial]
    fn application_default_source_names_well_known_file_type() {
        let home = tempfile::tempdir().expect("temp home");
        let well_known_path = home
            .path()
            .join(".config/gcloud/application_default_credentials.json");
        fs::create_dir_all(well_known_path.parent().expect("parent"))
            .expect("gcloud config dir");
        fs::write(&well_known_path, EXTERNAL_ACCOUNT_JSON)
            .expect("write well-known adc");
        let _home = ScopedEnv::set("HOME", home.path().to_str().expect("utf-8 path"));
        let _google_application_credentials =
            ScopedEnv::remove("GOOGLE_APPLICATION_CREDENTIALS");
        match ApplicationDefaultCredentialSource::detect() {
            ApplicationDefaultCredentialSource::WellKnownApplicationDefault {
                path,
                credential_type,
            } => {
                assert_eq!(path, well_known_path);
                assert_eq!(credential_type.as_deref(), Some("external_account"));
            }
            other => panic!("unexpected source: {other:?}"),
        }
    }

    #[test]
    #[serial]
    fn application_default_source_falls_back_to_metadata_server() {
        let home = tempfile::tempdir().expect("temp home");
        let _home = ScopedEnv::set("HOME", home.path().to_str().expect("utf-8 path"));
        let _google_application_credentials =
            ScopedEnv::remove("GOOGLE_APPLICATION_CREDENTIALS");
        match ApplicationDefaultCredentialSource::detect() {
            ApplicationDefaultCredentialSource::MetadataServer => {}
            other => panic!("unexpected source: {other:?}"),
        }
    }
}
