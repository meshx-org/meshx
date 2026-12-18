//! An app's `meshx:query/store@0.2.0`, answered in this process.
//!
//! The runtime binds the canonical WIT with the store's own generated types
//! (`meshx_query_store::bindings`): an app's `open`, then `client.query`
//! / `mutate` / `describe`, reach the shell's [`Store`] as they are, with no
//! wire and no copy between. HTTP is the web's, where the app and the store
//! are on two machines (fiber-server); here they're one program.
//!
//! A `client` is a number for the source's name; the shell holds the store,
//! the app never learns what's behind it.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use meshx_query_store::ClientHandle;
use wasmtime::component::{Accessor, HasData, Resource};

use crate::host::{Bound, State};

pub use meshx_query_store::bindings::meshx::query::{schema, store};

use store::StoreError;

/// A store's answer, later.
pub type Reply<T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send>>;

/// What answers an app's `meshx:query/store` calls, by the name of the
/// source the app opened.
pub trait Store: Send + Sync + 'static {
    /// Whether `source` is one the app may open.
    fn has_source(&self, source: &str) -> bool;
    fn query(&self, source: &str, q: store::Query) -> Reply<store::QueryResult>;
    fn mutate(&self, source: &str, batch: Vec<store::Mutation>) -> Reply<Vec<String>>;
    fn describe(&self, source: &str) -> Reply<schema::Description>;
}

/// At most this many clients open at once.
const MAX_CLIENTS: usize = 256;

/// An app's clients: each only its source's name.
#[derive(Default)]
pub(crate) struct Clients {
    sources: BTreeMap<u32, String>,
    next: u32,
}

/// How the app's store reaches its [`State`] from an async call: the
/// `meshx:query` functions are `async func`s, bound with store access.
pub(crate) struct Query;

impl HasData for Query {
    type Data<'a> = Bound;
}

/// An identifier: a letter, then letters, digits, `_` and `-`; at most 64.
fn is_valid_source(source: &str) -> bool {
    let mut chars = source.chars();
    source.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl State {
    fn the_store(&self) -> Result<Arc<dyn Store>, StoreError> {
        self.store
            .clone()
            .ok_or_else(|| StoreError::Unavailable("there's no store here".into()))
    }

    /// The store and the client's source.
    fn target(
        &self,
        client: &Resource<ClientHandle>,
    ) -> wasmtime::Result<(Arc<dyn Store>, String)> {
        let source = self
            .clients
            .sources
            .get(&client.rep())
            .cloned()
            .ok_or_else(|| wasmtime::Error::msg("no such store client"))?;
        let store = self
            .store
            .clone()
            .ok_or_else(|| wasmtime::Error::msg("a store client with no store"))?;
        Ok((store, source))
    }

    fn open(&mut self, source: String) -> Result<Resource<ClientHandle>, StoreError> {
        if !is_valid_source(&source) || !self.the_store()?.has_source(&source) {
            let quoted: String = source.chars().take(80).collect();
            return Err(StoreError::NotClaimed(format!(
                "no binding named {quoted:?}"
            )));
        }
        if self.clients.sources.len() >= MAX_CLIENTS {
            return Err(StoreError::LimitExceeded(
                "too many store clients open".into(),
            ));
        }
        self.clients.next += 1;
        let rep = self.clients.next;
        self.clients.sources.insert(rep, source);
        Ok(Resource::new_own(rep))
    }
}

impl schema::Host for Bound {}

impl store::Host for Bound {}

impl store::HostClient for Bound {
    async fn drop(&mut self, this: Resource<ClientHandle>) -> wasmtime::Result<()> {
        self.clients.sources.remove(&this.rep());
        Ok(())
    }
}

impl<T: Send + 'static> store::HostWithStore<T> for Query {
    async fn open(
        accessor: &Accessor<T, Self>,
        source: String,
    ) -> wasmtime::Result<Result<Resource<ClientHandle>, StoreError>> {
        Ok(accessor.with(|mut a| a.get().open(source)))
    }
}

impl<T: Send + 'static> store::HostClientWithStore<T> for Query {
    async fn query(
        accessor: &Accessor<T, Self>,
        this: Resource<ClientHandle>,
        q: store::Query,
    ) -> wasmtime::Result<Result<store::QueryResult, StoreError>> {
        let (store, source) = accessor.with(|mut a| a.get().target(&this))?;
        Ok(store.query(&source, q).await)
    }

    async fn mutate(
        accessor: &Accessor<T, Self>,
        this: Resource<ClientHandle>,
        batch: Vec<store::Mutation>,
    ) -> wasmtime::Result<Result<Vec<String>, StoreError>> {
        let (store, source) = accessor.with(|mut a| a.get().target(&this))?;
        Ok(store.mutate(&source, batch).await)
    }

    async fn describe(
        accessor: &Accessor<T, Self>,
        this: Resource<ClientHandle>,
    ) -> wasmtime::Result<Result<schema::Description, StoreError>> {
        let (store, source) = accessor.with(|mut a| a.get().target(&this))?;
        Ok(store.describe(&source).await)
    }
}

/// Links an app's `meshx:query/store@0.2.0` (and its types) to [`State`].
pub(crate) fn add_to_linker<T: Send + 'static>(
    linker: &mut wasmtime::component::Linker<T>,
    bound: fn(&mut T) -> Bound,
) -> wasmtime::Result<()> {
    store::add_to_linker::<T, Query>(linker, bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_identifiers() {
        assert!(is_valid_source("content"));
        assert!(is_valid_source("pages_2"));
        assert!(!is_valid_source("../etc"));
        assert!(!is_valid_source("2x"));
        assert!(!is_valid_source(""));
    }
}
