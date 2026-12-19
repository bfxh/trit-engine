//! Composable, validated entity queries over a [`Scene`].

use trit_scene::{validate_component_name, EntityId, Scene, SceneError};

/// A declarative, reusable entity filter.
///
/// Build a query with [`SceneQuery::new`] and the chained builder methods.
/// Component names passed to [`SceneQuery::with`] and [`SceneQuery::without`]
/// are validated immediately with [`trit_scene::validate_component_name`], so
/// an invalid name fails at build time. An empty query matches every entity.
///
/// ```
/// use trit_scene::Scene;
/// use trit_scene_runtime::SceneQuery;
///
/// let mut scene = Scene::new();
/// let hero = scene.spawn_named("hero").unwrap();
/// let _ = scene.spawn_named("prop").unwrap();
///
/// let query = SceneQuery::new()
///     .with("name").unwrap()
///     .without("hidden").unwrap()
///     .roots_only(true)
///     .visible_only(true)
///     .name_equals(Some("hero".to_owned()));
/// assert_eq!(query.run(&scene).unwrap(), vec![hero]);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneQuery {
    with: Vec<String>,
    without: Vec<String>,
    roots_only: bool,
    parent: Option<Option<EntityId>>,
    visible_only: bool,
    name_equals: Option<String>,
}

impl SceneQuery {
    /// Creates an empty query that matches every entity.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Requires the named component to be present.
    ///
    /// The component name is validated immediately; an invalid name returns
    /// [`SceneError::InvalidComponentName`].
    pub fn with(mut self, component: &str) -> Result<Self, SceneError> {
        validate_component_name(component)?;
        self.with.push(component.to_owned());
        Ok(self)
    }

    /// Requires the named component to be absent.
    ///
    /// The component name is validated immediately; an invalid name returns
    /// [`SceneError::InvalidComponentName`].
    pub fn without(mut self, component: &str) -> Result<Self, SceneError> {
        validate_component_name(component)?;
        self.without.push(component.to_owned());
        Ok(self)
    }

    /// When `true`, only entities without a parent match.
    #[must_use]
    pub fn roots_only(mut self, roots_only: bool) -> Self {
        self.roots_only = roots_only;
        self
    }

    /// Restricts matches to entities whose parent equals the given value:
    /// `parent(Some(p))` requires `entity.parent() == Some(p)`, while
    /// `parent(None)` requires a root (the same condition as
    /// `roots_only(true)`).
    #[must_use]
    pub fn parent(mut self, parent: Option<EntityId>) -> Self {
        self.parent = Some(parent);
        self
    }

    /// When `true`, only entities whose `visible` component is `true` match.
    ///
    /// A malformed `visible` value (for example an integer stored under
    /// `visible`) makes matching fail with
    /// [`SceneError::InvalidComponentValue`].
    #[must_use]
    pub fn visible_only(mut self, visible_only: bool) -> Self {
        self.visible_only = visible_only;
        self
    }

    /// Requires the `name` component to be text equal to this string.
    /// `None` clears the filter. Entities whose `name` component is absent or
    /// not text never match.
    #[must_use]
    pub fn name_equals(mut self, name: Option<String>) -> Self {
        self.name_equals = name;
        self
    }

    /// Whether `id` satisfies every configured condition.
    ///
    /// Returns [`SceneError::EntityNotFound`] when `id` is not a live entity,
    /// and [`SceneError::InvalidComponentValue`] when `visible_only` is set
    /// and the entity's `visible` component is malformed.
    pub fn matches(&self, scene: &Scene, id: EntityId) -> Result<bool, SceneError> {
        let entity = scene.entity(id).ok_or(SceneError::EntityNotFound(id))?;
        if self
            .with
            .iter()
            .any(|component| !entity.has_component(component))
        {
            return Ok(false);
        }
        if self
            .without
            .iter()
            .any(|component| entity.has_component(component))
        {
            return Ok(false);
        }
        if self.roots_only && entity.parent().is_some() {
            return Ok(false);
        }
        if let Some(expected_parent) = self.parent {
            if entity.parent() != expected_parent {
                return Ok(false);
            }
        }
        if self.visible_only && !scene.visible(id)? {
            return Ok(false);
        }
        if let Some(expected_name) = &self.name_equals {
            if entity.name() != Some(expected_name.as_str()) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Runs the query and returns matching entity identifiers in ascending
    /// order.
    pub fn run(&self, scene: &Scene) -> Result<Vec<EntityId>, SceneError> {
        let mut matched = Vec::new();
        for entity in scene.iter_entities() {
            if self.matches(scene, entity.id())? {
                matched.push(entity.id());
            }
        }
        Ok(matched)
    }
}
