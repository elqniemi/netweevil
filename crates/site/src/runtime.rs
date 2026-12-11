//! Loaded sites: the compiled graph behind a shared [`Router`], the input
//! for display, and a pool of query scratch buffers. [`SiteCatalog`] loads
//! sites on first use and reloads one when its manifest changes.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, bail};
use netweevil_core::LocalFrame;
use netweevil_indoor::{
    Closure, CompiledProfile, Input, Loc, QueryCtx, Route, Router, load_graph, parse_input,
};
use netweevil_persist::WorkspacePaths;
use netweevil_persist::indoor::{
    IndoorSiteManifest, read_indoor_site_manifest, read_indoor_site_manifests,
};

use crate::store::ring_contains;

/// Query scratch buffers kept per site.
const CTX_POOL: usize = 16;

/// One site ready for queries. Share it across threads.
pub struct IndoorSite {
    pub manifest: IndoorSiteManifest,
    pub input: Arc<Input>,
    pub router: Arc<Router>,
    ctx_pool: Arc<Mutex<Vec<QueryCtx>>>,
    /// Closed and slowed elements that every route of this site respects.
    closures: Vec<Closure>,
}

impl IndoorSite {
    /// Loads a site's input and compiled graph from its manifest.
    pub fn load(manifest: IndoorSiteManifest) -> Result<Self> {
        let text = std::fs::read_to_string(&manifest.input_path)
            .with_context(|| format!("reading {}", manifest.input_path))?;
        let input = parse_input(&text)?;
        let graph = load_graph(Path::new(&manifest.graph_path)).with_context(|| {
            format!(
                "reading indoor graph {}; import the site again",
                manifest.graph_path
            )
        })?;
        Ok(Self::new(manifest, input, Router::new(graph)))
    }

    pub fn new(manifest: IndoorSiteManifest, input: Input, router: Router) -> Self {
        Self {
            manifest,
            input: Arc::new(input),
            router: Arc::new(router),
            ctx_pool: Arc::default(),
            closures: vec![],
        }
    }

    /// This site with `closures` in force. Graph and buffers are shared, so
    /// this costs nothing that grows with the site.
    pub fn with_closures(&self, closures: Vec<Closure>) -> Self {
        Self {
            manifest: self.manifest.clone(),
            input: self.input.clone(),
            router: self.router.clone(),
            ctx_pool: self.ctx_pool.clone(),
            closures,
        }
    }

    /// Ids in `closures` that name no element and no space of the site.
    pub fn unknown_elements(&self, closures: &[Closure]) -> Vec<String> {
        let graph = &self.router.graph;
        let known = graph
            .elems
            .iter()
            .map(|element| element.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        let spaces = &graph.space_tri;
        closures
            .iter()
            .flat_map(|closure| {
                let elements = closure
                    .elements
                    .iter()
                    .filter(|id| !known.contains(id.as_str()));
                let spaces = closure
                    .spaces
                    .iter()
                    .filter(|id| !spaces.contains_key(id.as_str()));
                elements.chain(spaces).cloned()
            })
            .collect()
    }

    /// The route between two locators.
    pub(crate) fn route(
        &self,
        profile: &CompiledProfile,
        from: &Loc,
        to: &Loc,
    ) -> Result<Route, String> {
        self.with_ctx(|ctx| {
            if self.closures.is_empty() {
                self.router.route(ctx, profile, from, to)
            } else {
                let overlay = self.router.overlay(&self.closures);
                self.router.route_closed(ctx, profile, from, to, &overlay)
            }
        })
    }

    /// Seconds from `one` to each of `many` (`forward`), or from each of
    /// `many` to `one`; `None` without a way.
    pub(crate) fn durations(
        &self,
        profile: &CompiledProfile,
        one: &Loc,
        many: &[Loc],
        forward: bool,
    ) -> Result<Vec<Option<f64>>, String> {
        if !self.closures.is_empty() {
            // The one-to-many search takes no closures.
            return Ok(many
                .iter()
                .map(|other| {
                    let (from, to) = if forward { (one, other) } else { (other, one) };
                    self.route(profile, from, to).ok().map(|r| r.duration)
                })
                .collect());
        }
        let costs = self.with_ctx(|ctx| {
            if forward {
                self.router.costs_to(ctx, profile, one, many)
            } else {
                self.router.costs_from(ctx, profile, many, one)
            }
        })?;
        Ok(costs.into_iter().map(|c| c.map(|c| c.duration)).collect())
    }

    pub fn site_id(&self) -> &str {
        &self.manifest.site_id
    }

    pub fn frame(&self) -> &LocalFrame {
        &self.manifest.anchor
    }

    /// Runs `f` with a query context from the pool.
    pub fn with_ctx<T>(&self, f: impl FnOnce(&mut QueryCtx) -> T) -> T {
        let ctx = self
            .ctx_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let mut ctx = ctx.unwrap_or_else(|| self.router.ctx());
        let out = f(&mut ctx);
        let mut pool = self.ctx_pool.lock().unwrap_or_else(PoisonError::into_inner);
        if pool.len() < CTX_POOL {
            pool.push(ctx);
        }
        out
    }

    /// Whether `[lon, lat]` lies inside the site footprint.
    pub fn contains(&self, lon: f64, lat: f64) -> bool {
        ring_contains(&self.manifest.footprint, [lon, lat])
    }
}

/// Sites of a workspace, loaded on first use and shared. A clone shares the
/// loaded sites.
#[derive(Clone)]
pub struct SiteCatalog {
    paths: WorkspacePaths,
    loaded: Arc<Mutex<HashMap<String, Arc<IndoorSite>>>>,
    closures: HashMap<String, Vec<Closure>>,
}

impl SiteCatalog {
    pub fn new(paths: WorkspacePaths) -> Self {
        Self {
            paths,
            loaded: Arc::default(),
            closures: HashMap::new(),
        }
    }

    /// The same sites, the ones named with closures in force.
    pub fn with_closures(&self, closures: HashMap<String, Vec<Closure>>) -> Self {
        Self {
            paths: self.paths.clone(),
            loaded: self.loaded.clone(),
            closures,
        }
    }

    pub fn paths(&self) -> &WorkspacePaths {
        &self.paths
    }

    /// Every site manifest, sorted by id.
    pub fn manifests(&self) -> Result<Vec<IndoorSiteManifest>> {
        read_indoor_site_manifests(&self.paths)
    }

    /// A loaded site. A cached site is reused while its manifest is unchanged.
    pub fn get(&self, site_id: &str) -> Result<Arc<IndoorSite>> {
        let site = self.open(site_id)?;
        Ok(match self.closures.get(site_id) {
            Some(closures) => Arc::new(site.with_closures(closures.clone())),
            None => site,
        })
    }

    fn open(&self, site_id: &str) -> Result<Arc<IndoorSite>> {
        let manifest = read_indoor_site_manifest(&self.paths, site_id)?;
        if let Some(site) = self
            .loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(site_id)
            && site.manifest.created_at == manifest.created_at
        {
            return Ok(site.clone());
        }
        let site = Arc::new(IndoorSite::load(manifest)?);
        self.loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(site_id.to_string(), site.clone());
        Ok(site)
    }

    /// The site whose footprint contains `[lon, lat]` (the smallest when
    /// several do).
    pub fn site_at(&self, lon: f64, lat: f64) -> Result<Arc<IndoorSite>> {
        let mut best: Option<(f64, String)> = None;
        for m in self.manifests()? {
            if ring_contains(&m.footprint, [lon, lat]) {
                let area = (m.bbox[2] - m.bbox[0]) * (m.bbox[3] - m.bbox[1]);
                if best.as_ref().is_none_or(|b| area < b.0) {
                    best = Some((area, m.site_id));
                }
            }
        }
        match best {
            Some((_, id)) => self.get(&id),
            None => bail!("no indoor site contains ({lon}, {lat}); give site_id"),
        }
    }

    /// Drops a cached site (after it was removed or re-imported).
    pub fn forget(&self, site_id: &str) {
        self.loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(site_id);
    }
}
