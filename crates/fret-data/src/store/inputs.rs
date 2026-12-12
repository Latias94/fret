//! Reactive surface metrics, seat roles, and localization inputs.

use super::*;

pub(super) struct MountInput {
    pub(super) surface: NodeId,
    surface_generation: Arc<AtomicU64>,
    seat: SeatId,
    seat_generation: u64,
    profile: InputProfilePaths,
    motion: PathId,
    roles: Vec<MountInputRole>,
}

struct MountInputRole {
    name: SmolStr,
    binding: Arc<InputRoleBinding>,
    profile: InputProfilePaths,
    seat_generation: u64,
}

impl MountRuntime {
    pub(super) fn effect_seat(&self, tree: &UiTree, role: Option<&str>) -> Option<SeatId> {
        let (seat, generation) = if let Some(role) = role {
            let role = self
                .input
                .as_ref()?
                .roles
                .iter()
                .find(|entry| entry.name == role)?;
            (role.binding.seat(), role.seat_generation)
        } else {
            self.input.as_ref().map_or((SeatId::PRIMARY, 0), |input| {
                (input.seat, input.seat_generation)
            })
        };
        (tree.input_seat_generation(seat) == generation).then_some(seat)
    }
}

#[derive(Clone, Copy)]
struct InputProfilePaths([PathId; 3]);

#[derive(Clone, Copy)]
enum InputProfileValue {
    Text(&'static str),
    Bool(bool),
}

impl InputProfileValue {
    fn into_value(self) -> UiValue {
        match self {
            Self::Text(text) => Str(text.into()),
            Self::Bool(value) => Bool(value),
        }
    }

    fn matches(self, current: Option<&UiValue>) -> bool {
        match self {
            Self::Text(text) => current.and_then(UiValue::as_str) == Some(text),
            Self::Bool(value) => current.and_then(UiValue::as_bool) == Some(value),
        }
    }
}

impl InputProfilePaths {
    fn path(self, field: &str) -> Option<PathId> {
        let index = match field {
            "device" => 0,
            "glyph-family" => 1,
            "engaged" => 2,
            _ => return None,
        };
        Some(self.0[index])
    }

    fn values(tree: &UiTree, surface: NodeId, seat: SeatId) -> [InputProfileValue; 3] {
        [
            InputProfileValue::Text(tree.input_device_on(surface, seat).as_str()),
            InputProfileValue::Text(tree.controller_glyph_family_for_seat(seat).as_str()),
            InputProfileValue::Bool(tree.gamepad_engaged_for_seat(seat)),
        ]
    }
}
#[derive(Clone, Copy)]
pub(super) struct PublishedSurfaceEnvironment {
    pub(super) paths: [PathId; SURFACE_ENV_NAMES.len()],
    pub(super) last: Option<SurfaceEnvironment>,
    pub(super) metrics_published: bool,
    pub(super) preferences_published: bool,
}

pub(super) struct SurfaceRemovals {
    pub(super) cursor: RemovalCursor,
    pub(super) surfaces: usize,
}

data_records! {
    [Clone, Default] pub(super) struct Environment {
        pub(super) locale_revision: Option<Option<u64>>, pub(super) language: Option<(Direction, Option<SmolStr>)>,
        pub(super) system_locale: Option<(Direction, SmolStr)>,
    }
}

impl DataStore {
    pub(super) fn overlay_event_input(
        &self,
        overlay: &mut FxHashMap<PathId, UiValue>,
        event_input: (MountToken, &UiTree, SeatId, NodeId),
    ) {
        let (mount, tree, seat, surface) = event_input;
        if let Some(input) = self
            .mounts
            .get(&mount)
            .and_then(|mount| mount.input.as_ref())
        {
            for (path, seat) in std::iter::once((input.profile, seat)).chain(
                input
                    .roles
                    .iter()
                    .map(|role| (role.profile, role.binding.seat())),
            ) {
                overlay.extend(
                    path.0.into_iter().zip(
                        InputProfilePaths::values(tree, surface, seat)
                            .map(InputProfileValue::into_value),
                    ),
                );
            }
        }
    }

    pub(crate) fn register_mount_input(
        &mut self,
        tree: &UiTree,
        token: MountToken,
        surface: NodeId,
        seat: SeatId,
        roles: &[(SmolStr, SeatId)],
    ) {
        if self
            .mounts
            .get(&token)
            .is_none_or(|mount| mount.input.is_some())
        {
            return;
        }
        let reduced_motion = self.surface_reduced_motion(tree, surface);
        let mut allocate = |value| {
            let (path, index) = self.state.interner.insert_anonymous();
            self.init_path_slot(
                path,
                index,
                PathState {
                    origin: Token,
                    initialized: true,
                    ..Default::default()
                },
                value,
            );
            if self.journal.is_none() {
                self.mounts
                    .get_mut(&token)
                    .expect("active mount")
                    .owned_paths
                    .insert(path);
            }
            path
        };
        let motion = allocate(Bool(reduced_motion));
        let mut profile = |seat| {
            InputProfilePaths(
                InputProfilePaths::values(tree, surface, seat)
                    .map(|value| allocate(value.into_value())),
            )
        };
        let primary = profile(seat);
        let roles = roles
            .iter()
            .map(|(role, seat)| MountInputRole {
                name: role.clone(),
                binding: Arc::new(InputRoleBinding::new(*seat)),
                profile: profile(*seat),
                seat_generation: tree.input_seat_generation(*seat),
            })
            .collect();
        self.mounts.get_mut(&token).expect("active mount").input = Some(MountInput {
            surface,
            surface_generation: Arc::default(),
            seat,
            seat_generation: tree.input_seat_generation(seat),
            profile: primary,
            motion,
            roles,
        });
        if let Some(journal) = &mut self.journal {
            debug_assert_eq!(journal.mount, token);
            journal.input_registered = true;
        }
    }

    pub(crate) fn set_mount_input_surface(
        &mut self,
        tree: &UiTree,
        token: MountToken,
        surface: NodeId,
    ) {
        let Some(input) = self
            .mounts
            .get_mut(&token)
            .and_then(|mount| mount.input.as_mut())
        else {
            return;
        };
        if input.surface == surface {
            return;
        }
        input.surface = surface;
        input.surface_generation.fetch_add(1, Ordering::Relaxed);
        let routes: SmallVec<[_; 4]> = std::iter::once((input.profile, input.seat))
            .chain(
                input
                    .roles
                    .iter()
                    .map(|role| (role.profile, role.binding.seat())),
            )
            .collect();
        let motion = input.motion;
        for (path, seat) in routes {
            self.update_input_binding(tree, surface, seat, path, true);
        }
        self.set_source(motion, Bool(self.surface_reduced_motion(tree, surface)));
    }

    fn surface_reduced_motion(&self, tree: &UiTree, surface: NodeId) -> bool {
        self.surface_env
            .get(&(tree.id(), surface))
            .and_then(|env| env.last?.reduced_motion)
            .unwrap_or_else(|| tree.reduced_motion())
    }

    pub(crate) fn has_input_role(&self, token: MountToken, name: &str) -> bool {
        self.mount_input_role_seat(token, name).is_some()
    }

    fn mount_input_role(&self, token: MountToken, name: &str) -> Option<&MountInputRole> {
        self.mounts
            .get(&token)?
            .input
            .as_ref()?
            .roles
            .iter()
            .find(|role| role.name == name)
    }

    pub(crate) fn mount_input_role_seat(&self, token: MountToken, name: &str) -> Option<SeatId> {
        Some(self.mount_input_role(token, name)?.binding.seat())
    }

    #[cfg(feature = "source")]
    pub(crate) fn mount_input_roles(&self, token: MountToken) -> Vec<(SmolStr, SeatId)> {
        self.mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
            .into_iter()
            .flat_map(|input| &input.roles)
            .map(|role| (role.name.clone(), role.binding.seat()))
            .collect()
    }

    #[cfg(feature = "source")]
    pub(crate) fn mount_input_role_stamps(&self, token: MountToken) -> Vec<(SmolStr, SeatId, u64)> {
        self.mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
            .into_iter()
            .flat_map(|input| &input.roles)
            .map(|role| (role.name.clone(), role.binding.seat(), role.seat_generation))
            .collect()
    }

    #[cfg(feature = "source")]
    pub(crate) fn mount_presentation_seat_stamp(&self, token: MountToken) -> (SeatId, u64) {
        self.mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
            .map_or((SeatId::PRIMARY, 0), |input| {
                (input.seat, input.seat_generation)
            })
    }

    pub(crate) fn live_mount_input_role_seat(
        &self,
        tree: &UiTree,
        token: MountToken,
        name: &str,
    ) -> Option<SeatId> {
        let role = self.mount_input_role(token, name)?;
        let seat = role.binding.seat();
        (tree.input_seat_generation(seat) == role.seat_generation).then_some(seat)
    }

    pub(crate) fn set_mount_input_seat(&mut self, tree: &UiTree, token: MountToken, seat: SeatId) {
        if let Some(input) = self
            .mounts
            .get_mut(&token)
            .and_then(|mount| mount.input.as_mut())
        {
            let changed = input.seat != seat;
            input.seat = seat;
            input.seat_generation = tree.input_seat_generation(seat);
            let path = input.profile;
            let surface = input.surface;
            self.update_input_binding(tree, surface, seat, path, changed);
        }
    }

    pub(crate) fn mount_presentation_seat(&self, token: MountToken) -> SeatId {
        self.mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
            .map_or(SeatId::PRIMARY, |input| input.seat)
    }

    pub(crate) fn live_mount_presentation_seat(
        &self,
        tree: &UiTree,
        token: MountToken,
    ) -> Option<SeatId> {
        match self
            .mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
        {
            Some(input) => (tree.input_seat_generation(input.seat) == input.seat_generation)
                .then_some(input.seat),
            None => Some(SeatId::PRIMARY),
        }
    }

    #[cfg(feature = "source")]
    pub(crate) fn mount_presentation_surface(&self, token: MountToken) -> Option<NodeId> {
        Some(self.mounts.get(&token)?.input.as_ref()?.surface)
    }

    #[cfg(feature = "source")]
    pub(crate) fn bundle_input_route(
        &self,
        token: MountToken,
        role: Option<&str>,
    ) -> Option<AuthoredInputRoute> {
        let input = self.mounts.get(&token)?.input.as_ref()?;
        Some(AuthoredInputRoute {
            surface_generation: input.surface_generation.clone(),
            origin_seat: true,
            roles: role
                .and_then(|name| self.mount_input_role(token, name))
                .map(|role| role.binding.clone())
                .into_iter()
                .collect(),
        })
    }

    pub(crate) fn effect_seat(
        &self,
        tree: &UiTree,
        token: MountToken,
        role: Option<&str>,
    ) -> Option<SeatId> {
        self.mounts.get(&token)?.effect_seat(tree, role)
    }

    pub(crate) fn reads_mount_input(&self, expr: &Expr) -> bool {
        self.journal.as_ref().is_some_and(|journal| {
            self.authored_input_route(journal.mount, std::iter::once(expr))
                .is_some()
        })
    }

    pub(crate) fn authored_input_route<'a>(
        &self,
        mount: MountToken,
        expressions: impl IntoIterator<Item = &'a Expr>,
    ) -> Option<AuthoredInputRoute> {
        let input = self.mounts.get(&mount)?.input.as_ref()?;
        let mut pending = SmallVec::<[PathId; 4]>::from_iter(
            expressions.into_iter().flat_map(Expr::dependencies),
        );
        let mut seen = FxHashSet::default();
        let mut route = AuthoredInputRoute {
            surface_generation: input.surface_generation.clone(),
            origin_seat: false,
            roles: SmallVec::new(),
        };
        while let Some(path) = pending.pop() {
            if !seen.insert(path) {
                continue;
            }
            if input.profile.0.contains(&path) {
                route.origin_seat = true;
            } else if let Some(role) = input
                .roles
                .iter()
                .find(|role| role.profile.0.contains(&path))
            {
                if !route
                    .roles
                    .iter()
                    .any(|binding| Arc::ptr_eq(binding, &role.binding))
                {
                    route.roles.push(role.binding.clone());
                }
            } else if let Some(parent) = self.state.projection_parent(path) {
                pending.push(parent);
            } else if let Some(computed) = self.slot(path).and_then(|slot| slot.computed.as_ref()) {
                pending.extend(computed.expr.dependencies());
            }
        }
        (route.origin_seat || !route.roles.is_empty()).then_some(route)
    }

    pub(crate) fn scoped_projection_path(&self, name: &str) -> Option<PathId> {
        let input = self
            .mounts
            .get(&self.journal.as_ref()?.mount)?
            .input
            .as_ref()?;
        match name {
            INPUT_DEVICE_PATH => input.profile.path("device"),
            REDUCED_MOTION_PATH => Some(input.motion),
            name => {
                let name = name.strip_prefix("$input.")?;
                let Some((role, field)) = name.split_once('.') else {
                    return input.profile.path(name);
                };
                input
                    .roles
                    .iter()
                    .find(|entry| entry.name == role)?
                    .profile
                    .path(field)
            }
        }
    }

    pub(crate) fn set_mount_input_role(
        &mut self,
        tree: &UiTree,
        token: MountToken,
        role: &str,
        seat: SeatId,
    ) -> bool {
        let Some(input) = self
            .mounts
            .get_mut(&token)
            .and_then(|mount| mount.input.as_mut())
        else {
            return false;
        };
        let Some(role) = input.roles.iter_mut().find(|entry| entry.name == role) else {
            return false;
        };
        let changed = role.binding.rebind(seat);
        role.seat_generation = tree.input_seat_generation(seat);
        let path = role.profile;
        let surface = input.surface;
        self.update_input_binding(tree, surface, seat, path, changed);
        true
    }

    fn update_input_binding(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        profile: InputProfilePaths,
        changed: bool,
    ) {
        let generation = tree.input_seat_generation(seat);
        for (path, value) in profile
            .0
            .into_iter()
            .zip(InputProfilePaths::values(tree, surface, seat))
        {
            self.update_input_path(path, value.into_value(), generation, changed);
        }
    }

    fn update_input_path(&mut self, path: PathId, value: UiValue, generation: u64, changed: bool) {
        let index = self
            .state
            .interner
            .index(path)
            .expect("live input projection");
        let changed = changed || self.state.paths[index].input_generation != generation;
        if changed {
            self.touch(path);
            self.state.paths[index].input_generation = generation;
        }
        if !self.set_source(path, value) && changed {
            self.state.paths[index].revision = self.state.paths[index].revision.wrapping_add(1);
            let old = self.state.values.owned(index);
            self.value_changed(path, Some(&old), None);
        }
    }

    pub(crate) fn sync_mount_input(&mut self, tree: &UiTree) {
        let mut updates = SmallVec::<[(PathId, UiValue); 4]>::new();
        let mut profiles = SmallVec::<[(PathId, UiValue, u64); 12]>::new();
        for input in self
            .mounts
            .values()
            .filter(|mount| mount.tree == tree.id())
            .filter_map(|mount| mount.input.as_ref())
        {
            let surface = input.surface;
            for (path, seat) in std::iter::once((input.profile, input.seat)).chain(
                input
                    .roles
                    .iter()
                    .map(|role| (role.profile, role.binding.seat())),
            ) {
                let generation = tree.input_seat_generation(seat);
                let values = InputProfilePaths::values(tree, surface, seat);
                for (slot, value) in path.0.into_iter().zip(values) {
                    if !value.matches(self.public_value(slot))
                        || self
                            .slot(slot)
                            .is_some_and(|slot| slot.input_generation != generation)
                    {
                        profiles.push((slot, value.into_value(), generation));
                    }
                }
            }
            let motion = self.surface_reduced_motion(tree, surface);
            if self.public_value(input.motion).and_then(UiValue::as_bool) != Some(motion) {
                updates.push((input.motion, Bool(motion)));
            }
        }
        for (path, value) in updates {
            self.set_source(path, value);
        }
        for (path, value, generation) in profiles {
            self.update_input_path(path, value, generation, false);
        }
    }

    /// Publishes changed values to this surface's pre-interned reactive paths.
    pub fn set_surface_environment(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        environment: SurfaceEnvironment,
    ) {
        self.publish_surface_environment(tree, surface, environment, true);
    }

    /// Publishes geometry while preserving existing preferences and breakpoint thresholds.
    pub fn set_surface_metrics(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        environment: SurfaceEnvironment,
    ) {
        self.publish_surface_environment(tree, surface, environment, false);
    }

    fn publish_surface_environment(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        mut environment: SurfaceEnvironment,
        preferences: bool,
    ) {
        let key = (tree.id(), surface);
        let paths = if let Some(published) = self.surface_env.get(&key) {
            if !preferences && let Some(last) = published.last {
                environment.color_scheme = last.color_scheme;
                environment.high_contrast = last.high_contrast;
                environment.reduced_transparency = last.reduced_transparency;
                environment.reduced_motion = last.reduced_motion;
                environment.font_scale = last.font_scale;
                environment.hdr_headroom = last.hdr_headroom;
                environment.breakpoints = last.breakpoints;
            }
            if published.metrics_published
                && published.last == Some(environment)
                && (!preferences || published.preferences_published)
            {
                return;
            }
            let paths = published.paths;
            self.touch_surface(key);
            paths
        } else {
            self.register_surface_environment(tree, surface)
        };
        self.reap_dropped_mounts();
        let values = environment.metrics().into_iter().chain(
            preferences
                .then(|| environment.preferences())
                .into_iter()
                .flatten(),
        );
        for (path, value) in paths.into_iter().zip(values) {
            if self.public_value(path) != Some(&value) {
                self.set_source(path, value);
            }
        }
        let published = self
            .surface_env
            .get_mut(&key)
            .expect("registered surface environment");
        published.last = Some(environment);
        published.metrics_published = true;
        published.preferences_published |= preferences;
    }

    pub(super) fn touch_surface(&mut self, surface: (TreeId, NodeId)) {
        if let Some(journal) = &mut self.journal
            && !journal.surfaces.contains(&surface)
            && !journal
                .surface_updates
                .iter()
                .any(|(key, _)| *key == surface)
        {
            journal
                .surface_updates
                .push((surface, self.surface_env[&surface]));
        }
    }

    /// Returns the environment path for this tree and presenting surface.
    pub fn surface_environment_path(
        &self,
        tree: TreeId,
        surface: NodeId,
        name: &str,
    ) -> Option<PathId> {
        let published = self.surface_env.get(&(tree, surface))?;
        let index = SURFACE_ENV_NAMES.iter().position(|&field| field == name)?;
        Some(published.paths[index])
    }

    pub(crate) fn surface_environment(
        &self,
        tree: TreeId,
        surface: NodeId,
    ) -> Option<SurfaceEnvironment> {
        self.surface_env.get(&(tree, surface))?.last
    }

    pub(crate) fn publish_mount_surface(&mut self, tree: TreeId, token: MountToken, root: NodeId) {
        if let Some(environment) = self.surface_env.remove(&(tree, NodeId::default())) {
            self.surface_env.insert((tree, root), environment);
        }
        if let Some(input) = self
            .mounts
            .get_mut(&token)
            .and_then(|mount| mount.input.as_mut())
            && input.surface == NodeId::default()
        {
            input.surface = root;
        }
    }

    pub(crate) fn register_surface_environment(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
    ) -> [PathId; SURFACE_ENV_NAMES.len()] {
        let owner = tree.id();
        if let Some(published) = self.surface_env.get(&(owner, surface)) {
            return published.paths;
        }
        self.surface_removals
            .entry(owner)
            .or_insert_with(|| SurfaceRemovals {
                cursor: tree.removal_cursor(),
                surfaces: 0,
            })
            .surfaces += 1;
        // The surface and authored field name identify the token in `surface_env`.
        // Anonymous slots keep it outside the global path-name table.
        let paths = SURFACE_ENV_NAMES.map(|name| {
            let (id, index) = self.state.interner.insert_anonymous();
            self.init_path_slot(
                id,
                index,
                PathState {
                    origin: Token,
                    ..PathState::default()
                },
                if name == "$env.hdr-headroom" {
                    UiValue::F64(1.0)
                } else {
                    Null
                },
            );
            id
        });
        self.surface_env.insert(
            (owner, surface),
            PublishedSurfaceEnvironment {
                paths,
                last: None,
                metrics_published: false,
                preferences_published: false,
            },
        );
        if let Some(journal) = &mut self.journal {
            journal.surfaces.push((owner, surface));
        }
        paths
    }

    pub(super) fn take_surface_environment(
        &mut self,
        tree: TreeId,
        surface: NodeId,
    ) -> Option<PublishedSurfaceEnvironment> {
        let published = self.surface_env.remove(&(tree, surface))?;
        if let Some(removals) = self.surface_removals.get_mut(&tree) {
            removals.surfaces -= 1;
            if removals.surfaces == 0 {
                self.surface_removals.remove(&tree);
            }
        }
        Some(published)
    }

    pub(crate) fn remove_surface_environment(&mut self, tree: TreeId, surface: NodeId) {
        self.gpu_surface_limits.remove(&(tree, surface));
        if let Some(published) = self.take_surface_environment(tree, surface) {
            for path in published.paths {
                self.reset_source(path);
                self.remove_path_slot(path);
            }
        }
    }

    pub(super) fn prune_surface_environments(&mut self, tree: &UiTree) {
        let owner = tree.id();
        let Some(removals) = self.surface_removals.get_mut(&owner) else {
            return;
        };
        let gone: SmallVec<[_; 4]> = match tree.drain_removals(&mut removals.cursor) {
            Ok(removed) => removed
                .filter(|&surface| self.surface_env.contains_key(&(owner, surface)))
                .collect(),
            Err(_) => self
                .surface_env
                .keys()
                .filter_map(|&(id, surface)| {
                    (id == owner && tree.kind(surface).is_none()).then_some(surface)
                })
                .collect(),
        };
        for surface in gone {
            self.remove_surface_environment(owner, surface);
        }
    }

    /// Sets the fallback locale used when there is no application localizer.
    pub fn set_system_locale(&mut self, locale: Option<&str>, direction: Direction) {
        let environment = &mut self.state.environment;
        let previous = environment
            .system_locale
            .as_ref()
            .map(|(dir, tag)| (*dir, tag.as_str()));
        if previous != locale.map(|tag| (direction, tag)) {
            environment.system_locale = locale.map(|tag| (direction, tag.into()));
            if self.state.localizer.is_none() {
                environment.locale_revision = None;
                self.sync_localizer();
            }
        }
    }

    accessors! {
        /// Installs or clears the host's localizer and invalidates the cached locale revision.
        pub fn set_localizer(&mut self, localizer: Option<Box<dyn Localizer>>) -> () = {
            if localizer.is_some() || self.state.localizer.is_some() { self.state.environment.locale_revision = None; }
            self.state.localizer = localizer;
        };
        /// Returns the current localizer, if one is installed.
        pub fn localizer(&self) -> Option<&dyn Localizer> = self.state.localizer.as_deref();
        pub(crate) fn catalog_locale(&self) -> Option<&str> = self.localizer().map(Localizer::locale)
            .or_else(|| self.state.environment.system_locale.as_ref().map(|(_, tag)| tag.as_str()));
        /// Returns the injected localizer for host catalog updates.
        pub fn localizer_mut(&mut self) -> Option<&mut (dyn Localizer + 'static)> = self.state.localizer.as_deref_mut();
        /// Removes and returns the current localizer.
        pub fn take_localizer(&mut self) -> Option<Box<dyn Localizer>> = {
            let localizer = self.state.localizer.take();
            if localizer.is_some() { self.state.environment.locale_revision = None; }
            localizer
        };
        pub(crate) fn sync_localizer(&mut self) -> () = {
            let state = &mut self.state;
            let localizer = state.localizer.as_deref();
            let revision = localizer.map(Localizer::revision);
            if state.environment.locale_revision.replace(revision) == Some(revision) { return; }
            state.environment.language = Some(localizer.map_or_else(|| {
                state.environment.system_locale.as_ref().map_or((Direction::Ltr, None), |(direction, tag)| {
                    (*direction, Some(tag.clone()))
                })
            }, |host| (host.direction(), Some(host.locale().into()))));
            let stamp = state.paths[0].revision.wrapping_add(1);
            self.write(PathId::LOCALE_REV, I64(stamp as i64));
            for name in ["$locale.dir", "$locale.tag"] {
                if let Some(path) = self.find_path(name) { self.refresh_locale_token(path, name); }
            }
        };
        pub(crate) fn locale_direction(&self) -> Option<Direction> = Some(self.state.environment.language.as_ref()?.0);
        pub(crate) fn refresh_locale_token(&mut self, path: PathId, name: &str) -> () = {
            let value = match name {
                "$locale.dir" => if self.locale_direction().is_some_and(|direction| direction.is_rtl()) { "rtl" } else { "ltr" },
                "$locale.tag" => self.state.environment.language.as_ref().and_then(|(_, locale)| locale.as_deref()).unwrap_or("und"),
                _ => return,
            };
            let value = Str(value.into());
            let _ = self.set(path, value);
        };
        pub(crate) fn sync_tree_language(&mut self, tree: &mut UiTree) -> () = {
            if let Some((direction, locale)) = &self.state.environment.language { tree.set_root_language(*direction, locale.clone()); }
        };
    }
}
