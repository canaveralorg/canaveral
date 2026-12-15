use crate::{ApiResponse, Call, Error, EventStream};
use futures_util::stream;
use serde::Deserialize;
use serde_json::Value;

/// One page of a list.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub items: Vec<Value>,
    /// Pass it as [`crate::ListOptions::cursor`] to read the next page.
    pub next_cursor: Option<String>,
    /// Where a watch must start to miss nothing after this page. Some lists
    /// have none.
    pub watch_cursor: Option<String>,
}

impl<R> ApiResponse<R> {
    /// Read the body of a list operation.
    pub fn page(self) -> Result<Page, Error> {
        self.decode()
    }
}

/// Read a list page by page. `read` makes the call for a cursor:
///
/// ```no_run
/// # use canaveral_sdk::*;
/// # fn organisations(client: CanaveralClient) -> EventStream<Page> {
/// pages(move |cursor| client.list_organisations(ListOptions { cursor, limit: None }))
/// # }
/// ```
pub fn pages<R: 'static>(
    read: impl Fn(Option<String>) -> Call<R> + Send + Sync + 'static,
) -> EventStream<Page> {
    let first = Some((read, None));
    EventStream::new(stream::try_unfold(first, |state| async move {
        let Some((read, cursor)) = state else {
            return Ok(None);
        };
        let call = read(cursor);
        let page = call.untyped().send().await?.page()?;
        let next = page.next_cursor.clone().map(|cursor| (read, Some(cursor)));
        Ok(Some((page, next)))
    }))
}

/// All items of a list, with the watch checkpoint of its first page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Collected {
    pub items: Vec<Value>,
    /// Pass it to [`crate::CanaveralClient::watch_resources`].
    pub watch_cursor: Option<String>,
}

/// Read all pages of a list. See [`pages`] for `read`.
pub async fn collect_pages<R: 'static>(
    read: impl Fn(Option<String>) -> Call<R> + Send + Sync + 'static,
) -> Result<Collected, Error> {
    let mut pages = pages(read);
    let mut collected = Collected::default();
    let mut first = true;
    while let Some(page) = pages.next().await {
        let page = page?;
        if std::mem::take(&mut first) {
            collected.watch_cursor = page.watch_cursor;
        }
        collected.items.extend(page.items);
    }
    Ok(collected)
}
