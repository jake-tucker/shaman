//! Immutable session-owned published visuals (`#1223`, `#1211`).
//!
//! Each published visual belongs strictly to one Session (`ON DELETE CASCADE`)
//! and persists its exact authored HTML document, captured still preview,
//! layout measurements, and content-addressed asset bindings. Reads always
//! filter by BOTH `(session_id, visual_id)` (and `session_visual_assets` for
//! assets), so content hashes or visual IDs alone never grant access across
//! Sessions.

use diesel::{
    OptionalExtension, SqliteConnection,
    dsl::{exists, not},
    prelude::*,
};

use crate::protocol::{
    PublishedVisualSummary, SessionId, SessionTimestamp, VisualAssetBinding, VisualId,
    VisualMeasurements,
};

use super::{
    StorageError, StorageRepository, on_blocking_task, session_visual_assets, session_visuals,
    visual_asset_blobs,
};

/// One captured asset blob persisted alongside a published visual.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NewVisualAsset {
    pub(crate) key: String,
    pub(crate) content_hash: String,
    pub(crate) mime_type: String,
    pub(crate) bytes: Vec<u8>,
}

/// Complete immutable published visual document and all bound captured assets
/// read atomically for standalone offline HTML export (`#1238`, `#1211`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PublishedVisualBundle {
    pub(crate) visual_id: VisualId,
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) measurements: VisualMeasurements,
    pub(crate) document_html: Vec<u8>,
    pub(crate) assets: Vec<NewVisualAsset>,
}

/// Complete immutable visual record to persist atomically in SQLite before
/// `publish_visual` returns its [`VisualId`] and `shaman-visual` reference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NewPublishedVisual {
    pub(crate) id: VisualId,
    pub(crate) session_id: SessionId,
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) measurements: VisualMeasurements,
    pub(crate) still_mime_type: String,
    pub(crate) still_width: u32,
    pub(crate) still_height: u32,
    pub(crate) still_bytes: Vec<u8>,
    pub(crate) document_html: Vec<u8>,
    pub(crate) assets: Vec<NewVisualAsset>,
    pub(crate) created_at: SessionTimestamp,
}

#[derive(Insertable)]
#[diesel(table_name = session_visuals)]
struct SessionVisualInsert<'a> {
    id: &'a str,
    session_id: &'a str,
    title: &'a str,
    description: &'a str,
    viewport_width: i64,
    content_width: i64,
    content_height: i64,
    captured_height: i64,
    truncated: i32,
    horizontal_overflow: i32,
    still_mime_type: &'a str,
    still_width: i64,
    still_height: i64,
    still_bytes: &'a [u8],
    document_html: &'a [u8],
    created_at: i64,
}

#[derive(Insertable)]
#[diesel(table_name = visual_asset_blobs)]
struct VisualAssetBlobInsert<'a> {
    content_hash: &'a str,
    mime_type: &'a str,
    byte_length: i64,
    bytes: &'a [u8],
    created_at: i64,
}

#[derive(Insertable)]
#[diesel(table_name = session_visual_assets)]
struct SessionVisualAssetInsert<'a> {
    visual_id: &'a str,
    asset_key: &'a str,
    content_hash: &'a str,
}

#[derive(Queryable)]
struct VisualSummaryRow {
    id: String,
    title: String,
    description: String,
    viewport_width: i64,
    content_width: i64,
    content_height: i64,
    captured_height: i64,
    truncated: i32,
    horizontal_overflow: i32,
    still_mime_type: String,
    still_width: i64,
    still_height: i64,
    still_bytes_len: i64,
    document_bytes_len: i64,
    created_at: i64,
}

fn millis(moment: SessionTimestamp) -> i64 {
    i64::try_from(moment.0).unwrap_or(i64::MAX)
}

impl StorageRepository {
    /// Atomically persists an immutable published visual and its captured asset
    /// bindings under `visual.session_id`.
    pub(crate) async fn store_published_visual(
        &self,
        visual: NewPublishedVisual,
    ) -> Result<(), StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("store published visual", move || {
            let session_id_str = visual.session_id.to_string();
            let created_at = millis(visual.created_at);
            let mut connection = super::connect(&path)?;
            super::in_transaction(&mut connection, |connection| {
                let row = SessionVisualInsert {
                    id: visual.id.as_str(),
                    session_id: &session_id_str,
                    title: &visual.title,
                    description: &visual.description,
                    viewport_width: i64::from(visual.measurements.viewport_width),
                    content_width: i64::from(visual.measurements.content_width),
                    content_height: i64::from(visual.measurements.content_height),
                    captured_height: i64::from(visual.measurements.captured_height),
                    truncated: i32::from(visual.measurements.truncated),
                    horizontal_overflow: i32::from(visual.measurements.horizontal_overflow),
                    still_mime_type: &visual.still_mime_type,
                    still_width: i64::from(visual.still_width),
                    still_height: i64::from(visual.still_height),
                    still_bytes: &visual.still_bytes,
                    document_html: &visual.document_html,
                    created_at,
                };
                diesel::insert_into(session_visuals::table)
                    .values(&row)
                    .execute(connection)?;

                for asset in &visual.assets {
                    let blob = VisualAssetBlobInsert {
                        content_hash: &asset.content_hash,
                        mime_type: &asset.mime_type,
                        byte_length: i64::try_from(asset.bytes.len()).unwrap_or(i64::MAX),
                        bytes: &asset.bytes,
                        created_at,
                    };
                    diesel::insert_into(visual_asset_blobs::table)
                        .values(&blob)
                        .on_conflict(visual_asset_blobs::content_hash)
                        .do_nothing()
                        .execute(connection)?;

                    let link = SessionVisualAssetInsert {
                        visual_id: visual.id.as_str(),
                        asset_key: &asset.key,
                        content_hash: &asset.content_hash,
                    };
                    diesel::insert_into(session_visual_assets::table)
                        .values(&link)
                        .execute(connection)?;
                }
                Ok(())
            })
            .map_err(|message| StorageError::Write {
                session_id: visual.session_id,
                message,
            })
        })
        .await
    }

    /// Reads lightweight metadata for one published visual belonging to
    /// `session_id` (without reading the HTML document or still PNG bytes into
    /// memory).
    pub(crate) async fn published_visual_summary(
        &self,
        session_id: SessionId,
        visual_id: VisualId,
    ) -> Result<Option<PublishedVisualSummary>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("read published visual summary", move || {
            let mut connection = super::connect(&path)?;
            let row = session_visuals::table
                .filter(session_visuals::id.eq(visual_id.as_str()))
                .filter(session_visuals::session_id.eq(session_id.to_string()))
                .select((
                    session_visuals::id,
                    session_visuals::title,
                    session_visuals::description,
                    session_visuals::viewport_width,
                    session_visuals::content_width,
                    session_visuals::content_height,
                    session_visuals::captured_height,
                    session_visuals::truncated,
                    session_visuals::horizontal_overflow,
                    session_visuals::still_mime_type,
                    session_visuals::still_width,
                    session_visuals::still_height,
                    diesel::dsl::sql::<diesel::sql_types::BigInt>("length(still_bytes)"),
                    diesel::dsl::sql::<diesel::sql_types::BigInt>("length(document_html)"),
                    session_visuals::created_at,
                ))
                .first::<VisualSummaryRow>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))?;

            let Some(row) = row else {
                return Ok(None);
            };
            let asset_rows =
                session_visual_assets::table
                    .inner_join(visual_asset_blobs::table.on(
                        session_visual_assets::content_hash.eq(visual_asset_blobs::content_hash),
                    ))
                    .filter(session_visual_assets::visual_id.eq(&row.id))
                    .order(session_visual_assets::asset_key.asc())
                    .select((
                        session_visual_assets::asset_key,
                        session_visual_assets::content_hash,
                        visual_asset_blobs::mime_type,
                        visual_asset_blobs::byte_length,
                    ))
                    .load::<(String, String, String, i64)>(&mut connection)
                    .map_err(|error| StorageError::Read(error.to_string()))?;

            let assets = asset_rows
                .into_iter()
                .map(
                    |(key, content_hash, mime_type, byte_length)| VisualAssetBinding {
                        key,
                        content_hash,
                        mime_type,
                        byte_length: u64::try_from(byte_length).unwrap_or(0),
                    },
                )
                .collect();

            let Some(visual_id) = VisualId::parse(&row.id) else {
                return Err(StorageError::Read(format!(
                    "stored visual id is invalid: {}",
                    row.id
                )));
            };

            Ok(Some(PublishedVisualSummary {
                visual_id,
                title: row.title,
                description: row.description,
                measurements: VisualMeasurements {
                    viewport_width: u32::try_from(row.viewport_width).unwrap_or(0),
                    content_width: u32::try_from(row.content_width).unwrap_or(0),
                    content_height: u32::try_from(row.content_height).unwrap_or(0),
                    captured_height: u32::try_from(row.captured_height).unwrap_or(0),
                    truncated: row.truncated != 0,
                    horizontal_overflow: row.horizontal_overflow != 0,
                },
                document_bytes: u64::try_from(row.document_bytes_len).unwrap_or(0),
                still_bytes: u64::try_from(row.still_bytes_len).unwrap_or(0),
                still_mime_type: row.still_mime_type,
                still_width: u32::try_from(row.still_width).unwrap_or(0),
                still_height: u32::try_from(row.still_height).unwrap_or(0),
                assets,
                created_at: SessionTimestamp(u64::try_from(row.created_at).unwrap_or(0)),
            }))
        })
        .await
    }

    /// Reads the captured still preview MIME type and bytes for one published
    /// visual owned by `session_id`.
    pub(crate) async fn published_visual_still(
        &self,
        session_id: SessionId,
        visual_id: VisualId,
    ) -> Result<Option<(String, Vec<u8>)>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("read published visual still", move || {
            let mut connection = super::connect(&path)?;
            session_visuals::table
                .filter(session_visuals::id.eq(visual_id.as_str()))
                .filter(session_visuals::session_id.eq(session_id.to_string()))
                .select((
                    session_visuals::still_mime_type,
                    session_visuals::still_bytes,
                ))
                .first::<(String, Vec<u8>)>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))
        })
        .await
    }

    /// Reads the exact authored HTML document bytes for one published visual
    /// owned by `session_id`.
    pub(crate) async fn published_visual_document(
        &self,
        session_id: SessionId,
        visual_id: VisualId,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("read published visual document", move || {
            let mut connection = super::connect(&path)?;
            session_visuals::table
                .filter(session_visuals::id.eq(visual_id.as_str()))
                .filter(session_visuals::session_id.eq(session_id.to_string()))
                .select(session_visuals::document_html)
                .first::<Vec<u8>>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))
        })
        .await
    }

    /// Reads one captured asset bound by `(session_id, visual_id)` under
    /// `content_hash`. Never grants access by `content_hash` alone.
    pub(crate) async fn published_visual_asset(
        &self,
        session_id: SessionId,
        visual_id: VisualId,
        content_hash: String,
    ) -> Result<Option<(String, Vec<u8>)>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("read published visual asset", move || {
            let mut connection = super::connect(&path)?;
            session_visuals::table
                .inner_join(
                    session_visual_assets::table
                        .on(session_visual_assets::visual_id.eq(session_visuals::id)),
                )
                .inner_join(
                    visual_asset_blobs::table
                        .on(visual_asset_blobs::content_hash
                            .eq(session_visual_assets::content_hash)),
                )
                .filter(session_visuals::id.eq(visual_id.as_str()))
                .filter(session_visuals::session_id.eq(session_id.to_string()))
                .filter(session_visual_assets::content_hash.eq(&content_hash))
                .select((visual_asset_blobs::mime_type, visual_asset_blobs::bytes))
                .first::<(String, Vec<u8>)>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))
        })
        .await
    }

    /// Reads the complete immutable document and all bound captured assets for
    /// one published visual owned by `session_id` in one consistent read so
    /// standalone HTML export never rereads source files or observes partial
    /// asset sets.
    pub(crate) async fn published_visual_bundle(
        &self,
        session_id: SessionId,
        visual_id: VisualId,
    ) -> Result<Option<PublishedVisualBundle>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("read published visual export bundle", move || {
            let mut connection = super::connect(&path)?;
            let row = session_visuals::table
                .filter(session_visuals::id.eq(visual_id.as_str()))
                .filter(session_visuals::session_id.eq(session_id.to_string()))
                .select((
                    session_visuals::id,
                    session_visuals::title,
                    session_visuals::description,
                    session_visuals::viewport_width,
                    session_visuals::content_width,
                    session_visuals::content_height,
                    session_visuals::captured_height,
                    session_visuals::truncated,
                    session_visuals::horizontal_overflow,
                    session_visuals::document_html,
                ))
                .first::<(
                    String,
                    String,
                    String,
                    i64,
                    i64,
                    i64,
                    i64,
                    i32,
                    i32,
                    Vec<u8>,
                )>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))?;

            let Some((
                id,
                title,
                description,
                viewport_width,
                content_width,
                content_height,
                captured_height,
                truncated,
                horizontal_overflow,
                document_html,
            )) = row
            else {
                return Ok(None);
            };

            let asset_rows =
                session_visual_assets::table
                    .inner_join(visual_asset_blobs::table.on(
                        session_visual_assets::content_hash.eq(visual_asset_blobs::content_hash),
                    ))
                    .filter(session_visual_assets::visual_id.eq(&id))
                    .order(session_visual_assets::asset_key.asc())
                    .select((
                        session_visual_assets::asset_key,
                        session_visual_assets::content_hash,
                        visual_asset_blobs::mime_type,
                        visual_asset_blobs::bytes,
                    ))
                    .load::<(String, String, String, Vec<u8>)>(&mut connection)
                    .map_err(|error| StorageError::Read(error.to_string()))?;

            let Some(parsed_id) = VisualId::parse(&id) else {
                return Err(StorageError::Read(format!(
                    "stored visual id is invalid: {id}"
                )));
            };

            let assets = asset_rows
                .into_iter()
                .map(|(key, content_hash, mime_type, bytes)| NewVisualAsset {
                    key,
                    content_hash,
                    mime_type,
                    bytes,
                })
                .collect();

            Ok(Some(PublishedVisualBundle {
                visual_id: parsed_id,
                title,
                description,
                measurements: VisualMeasurements {
                    viewport_width: u32::try_from(viewport_width).unwrap_or(0),
                    content_width: u32::try_from(content_width).unwrap_or(0),
                    content_height: u32::try_from(content_height).unwrap_or(0),
                    captured_height: u32::try_from(captured_height).unwrap_or(0),
                    truncated: truncated != 0,
                    horizontal_overflow: horizontal_overflow != 0,
                },
                document_html,
                assets,
            }))
        })
        .await
    }
}

/// Content hashes of visual assets referenced by any visual of `session_id`,
/// collected right before deleting the Session so unreferenced blobs can be
/// pruned in the same transaction.
pub(super) fn session_visual_asset_hashes(
    connection: &mut SqliteConnection,
    session_id: &str,
) -> Result<Vec<String>, diesel::result::Error> {
    session_visuals::table
        .inner_join(
            session_visual_assets::table
                .on(session_visual_assets::visual_id.eq(session_visuals::id)),
        )
        .filter(session_visuals::session_id.eq(session_id))
        .select(session_visual_assets::content_hash)
        .distinct()
        .load::<String>(connection)
}

/// Deletes any `visual_asset_blobs` in `candidates` that no remaining visual in
/// `session_visual_assets` references.
pub(super) fn delete_unreferenced_visual_assets(
    connection: &mut SqliteConnection,
    candidates: &[String],
) -> Result<usize, diesel::result::Error> {
    if candidates.is_empty() {
        return Ok(0);
    }
    diesel::delete(
        visual_asset_blobs::table
            .filter(visual_asset_blobs::content_hash.eq_any(candidates))
            .filter(not(exists(session_visual_assets::table.filter(
                session_visual_assets::content_hash.eq(visual_asset_blobs::content_hash),
            )))),
    )
    .execute(connection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sessions;

    fn insert_fixture_session(repo: &StorageRepository, id: SessionId) {
        let mut connection = super::super::connect(&repo.database_path).expect("connect");
        diesel::insert_into(sessions::table)
            .values((
                sessions::id.eq(id.to_string()),
                sessions::title.eq("fixture"),
                sessions::created_at.eq(0),
                sessions::updated_at.eq(0),
                sessions::workspace.eq("{}"),
                sessions::agent_selection_availability.eq("unavailable"),
                sessions::status.eq("idle"),
                sessions::revision.eq(0),
                sessions::brokered.eq(false),
            ))
            .execute(&mut connection)
            .expect("insert fixture session");
    }

    #[tokio::test]
    async fn visual_storage_enforces_session_ownership_deduplicates_shared_assets_and_cleans_up_on_delete()
     {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = StorageRepository::open(dir.path())
            .await
            .expect("open repo");

        let session_a = SessionId::new();
        let session_b = SessionId::new();
        insert_fixture_session(&repo, session_a);
        insert_fixture_session(&repo, session_b);

        let shared_hash = "deadbeef01".to_owned();
        let unique_hash = "cafebabe02".to_owned();
        let vis_a = VisualId::fresh();
        let vis_b = VisualId::fresh();

        repo.store_published_visual(NewPublishedVisual {
            id: vis_a.clone(),
            session_id: session_a,
            title: "Chart A".to_owned(),
            description: "First session chart comparing build times.".to_owned(),
            measurements: VisualMeasurements {
                viewport_width: 760,
                content_width: 760,
                content_height: 360,
                captured_height: 360,
                truncated: false,
                horizontal_overflow: false,
            },
            still_mime_type: "image/png".to_owned(),
            still_width: 760,
            still_height: 360,
            still_bytes: b"\x89PNG\r\n\x1a\nA".to_vec(),
            document_html: b"<!doctype html><p>A</p>".to_vec(),
            assets: vec![
                NewVisualAsset {
                    key: "shared.js".to_owned(),
                    content_hash: shared_hash.clone(),
                    mime_type: "application/javascript".to_owned(),
                    bytes: b"console.log('shared');".to_vec(),
                },
                NewVisualAsset {
                    key: "only-a.png".to_owned(),
                    content_hash: unique_hash.clone(),
                    mime_type: "image/png".to_owned(),
                    bytes: b"unique-a-bytes".to_vec(),
                },
            ],
            created_at: SessionTimestamp(100),
        })
        .await
        .expect("store visual A");

        repo.store_published_visual(NewPublishedVisual {
            id: vis_b.clone(),
            session_id: session_b,
            title: "Chart B".to_owned(),
            description: "Second session chart sharing the same library asset.".to_owned(),
            measurements: VisualMeasurements {
                viewport_width: 760,
                content_width: 760,
                content_height: 400,
                captured_height: 400,
                truncated: false,
                horizontal_overflow: false,
            },
            still_mime_type: "image/png".to_owned(),
            still_width: 760,
            still_height: 400,
            still_bytes: b"\x89PNG\r\n\x1a\nB".to_vec(),
            document_html: b"<!doctype html><p>B</p>".to_vec(),
            assets: vec![NewVisualAsset {
                key: "shared.js".to_owned(),
                content_hash: shared_hash.clone(),
                mime_type: "application/javascript".to_owned(),
                bytes: b"console.log('shared');".to_vec(),
            }],
            created_at: SessionTimestamp(200),
        })
        .await
        .expect("store visual B");

        // Authorised owner reads succeed.
        let summary_a = repo
            .published_visual_summary(session_a, vis_a.clone())
            .await
            .expect("summary query")
            .expect("visual A exists");
        assert_eq!(summary_a.title, "Chart A");
        assert_eq!(summary_a.assets.len(), 2);
        assert_eq!(
            repo.published_visual_document(session_a, vis_a.clone())
                .await
                .unwrap(),
            Some(b"<!doctype html><p>A</p>".to_vec())
        );
        assert_eq!(
            repo.published_visual_still(session_a, vis_a.clone())
                .await
                .unwrap(),
            Some(("image/png".to_owned(), b"\x89PNG\r\n\x1a\nA".to_vec()))
        );
        assert_eq!(
            repo.published_visual_asset(session_a, vis_a.clone(), unique_hash.clone())
                .await
                .unwrap(),
            Some(("image/png".to_owned(), b"unique-a-bytes".to_vec()))
        );

        // Cross-session access is strictly denied — even for valid IDs or hashes.
        assert_eq!(
            repo.published_visual_summary(session_b, vis_a.clone())
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            repo.published_visual_still(session_b, vis_a.clone())
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            repo.published_visual_document(session_b, vis_a.clone())
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            repo.published_visual_asset(session_b, vis_b.clone(), unique_hash.clone())
                .await
                .unwrap(),
            None,
            "session B cannot read session A's unbound asset by content hash"
        );

        // Deleting session A cascades visual A + unique_hash, while leaving session B & shared_hash intact.
        repo.delete_session_for_tests(session_a)
            .expect("delete session A");
        assert_eq!(
            repo.published_visual_summary(session_a, vis_a.clone())
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            repo.published_visual_document(session_b, vis_b.clone())
                .await
                .unwrap(),
            Some(b"<!doctype html><p>B</p>".to_vec())
        );
        assert_eq!(
            repo.published_visual_asset(session_b, vis_b.clone(), shared_hash.clone())
                .await
                .unwrap(),
            Some((
                "application/javascript".to_owned(),
                b"console.log('shared');".to_vec()
            ))
        );

        // Verify unique_hash blob was actually pruned from visual_asset_blobs while shared_hash stayed.
        {
            let mut conn = super::super::connect(&repo.database_path).unwrap();
            let remaining: Vec<String> = visual_asset_blobs::table
                .select(visual_asset_blobs::content_hash)
                .load(&mut conn)
                .unwrap();
            assert_eq!(remaining, vec![shared_hash.clone()]);
        }

        // Deleting session B removes the final reference and prunes shared_hash too.
        repo.delete_session_for_tests(session_b)
            .expect("delete session B");
        {
            let mut conn = super::super::connect(&repo.database_path).unwrap();
            let remaining: Vec<String> = visual_asset_blobs::table
                .select(visual_asset_blobs::content_hash)
                .load(&mut conn)
                .unwrap();
            assert!(remaining.is_empty(), "all unreferenced asset blobs pruned");
        }
    }
}
