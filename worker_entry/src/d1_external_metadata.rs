//! Buffered public metadata: D1 is the commit point, not HTTP EOF.

use narou_rs::application::ApplicationError;
use narou_rs::application::external_api::{
    ExternalList, ExternalListRequest, ExternalMetadataSource, ExternalNovel, ExternalTag,
};
use narou_rs::platform::repository::NovelMetadataPage;

use super::{
    ClosedMetadataGates, D1NovelRepository, HashMap, HashSet, MetadataIdentity, MetadataView,
    NovelFilter, NovelId, NovelQuery, PlatformFuture, WebListInputs, ensure_batch_success, worker_error,
};

impl D1NovelRepository {
    async fn public_snapshot(
        &self,
        query: NovelQuery,
        inputs: &mut WebListInputs,
        view: MetadataView,
    ) -> Result<(NovelMetadataPage, HashMap<i64, String>), ApplicationError> {
        self.metadata_snapshot(query, inputs.raw_members.take(), view).await
            .map_err(ApplicationError::platform)?
            .ok_or_else(|| ApplicationError::Conflict("virtual membership changed during read".into()))
    }
}

impl ExternalMetadataSource for D1NovelRepository {
    fn list<'a>(&'a self, request: &'a ExternalListRequest)
        -> PlatformFuture<'a, Result<ExternalList, ApplicationError>>
    {
        Box::pin(async move {
            let mut inputs = self.web_list_inputs(request.include_hidden).await.map_err(ApplicationError::platform)?;
            // D1 evaluates frozen status against the table in the snapshot itself.
            let mut query = request.query(inputs.hidden.as_ref(), &HashSet::new(), &inputs.members, inputs.attribute_tags_enabled);
            query.filter.virtual_member_ncodes = (!inputs.virtual_member_ncodes.is_empty())
                .then(|| inputs.virtual_member_ncodes.clone());
            let (page, titles) = self.public_snapshot(query, &mut inputs, MetadataView::ExternalList).await?;
            Ok(ExternalList::from_snapshot(request, page, &inputs.members, &titles, inputs.attribute_tags_enabled))
        })
    }

    fn novel(&self, id: i64) -> PlatformFuture<'_, Result<ExternalNovel, ApplicationError>> {
        Box::pin(async move {
            let mut inputs = self.web_list_inputs(true).await.map_err(ApplicationError::platform)?;
            let filter = NovelFilter { ids: Some(vec![NovelId(id)]), ..NovelFilter::default() };
            let query = NovelQuery::page(filter, Default::default(), 0, 1);
            let (page, mut titles) = self.public_snapshot(query, &mut inputs, MetadataView::ExternalNovel).await?;
            let record = page.records.first().ok_or_else(|| ApplicationError::NotFound(format!("作品が見つかりません: {id}")))?;
            let owner = inputs.members.owner_of(id);
            Ok(ExternalNovel::from_record(
                record, &page.frozen_ids, owner, owner.and_then(|id| titles.remove(&id)), inputs.attribute_tags_enabled,
            ))
        })
    }

    fn tags(&self) -> PlatformFuture<'_, Result<Vec<ExternalTag>, ApplicationError>> {
        Box::pin(async move { self.public_tags().await.map_err(ApplicationError::platform) })
    }
}

impl D1NovelRepository {
    async fn public_tags(&self) -> super::Result<Vec<ExternalTag>> {
        #[derive(serde::Deserialize)]
        struct TagCount { name: String, count: usize }
        let db = self.db.primary_view();
        let results = db.batch(vec![
            db.prepare(ClosedMetadataGates::SELECT),
            // Only inspect record identities if a gate is closed. Use the same
            // Rust prefix rules as the content path, even for unbound legacy rows.
            db.prepare("SELECT n.sitename,n.file_title,n.use_subdirectory
                FROM (SELECT 1 FROM novel_access_gates WHERE closed=1 LIMIT 1) g CROSS JOIN novels n"),
            // tags_json is the record's authoritative tags, including old rows
            // that may not have a populated search index.
            db.prepare("SELECT t.value AS name, COUNT(*) AS count FROM novels n, json_each(n.tags_json) t
                WHERE t.type='text' GROUP BY t.value COLLATE BINARY ORDER BY t.value COLLATE BINARY"),
        ]).await.map_err(worker_error)?;
        ensure_batch_success(&results)?;
        let [gates, identities, tags]: [_; 3] = results.try_into()
            .map_err(|_| worker_error("incomplete tag snapshot"))?;
        let closed = ClosedMetadataGates::from_result(gates)?;
        for identity in identities.results::<MetadataIdentity>().map_err(worker_error)? {
            closed.check(&identity.sitename, &identity.file_title, identity.use_subdirectory != 0)?;
        }
        Ok(tags.results::<TagCount>().map_err(worker_error)?.into_iter()
            .filter(|row| !narou_rs::virtual_novel::is_internal_tag(&row.name))
            .map(|TagCount { name, count }| ExternalTag { name, count }).collect())
    }
}
