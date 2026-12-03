//! Shared runtime/editor action controller integration.
use super::*;
use idtx_scene::playback::{self, ClipTransport};
use idtx_usd::PrimId;
use std::collections::{HashMap, HashSet};

// SDK Animations::asset_on uses this reserved, non-authored transport label.
const ASSET_TIMELINE: &str = "__idtx_asset_timeline";

fn asset_targets(world: &idtx_scene::bevy_ecs::world::World, entity: idtx_scene::bevy_ecs::entity::Entity) -> Option<Vec<PrimId>> {
    let owner = world.get::<PrimNode>(entity)?;
    world.get::<idtx_scene::CollisionBodyComp>(entity)?;
    // A fresh payload has PackedStageMetadata; a flattened private base after
    // commit/rejoin has the same body/child hierarchy but no composition marker.
    let targets: Vec<_> = world.iter_entities().filter_map(|child| child.get::<PrimNode>().filter(|node|
            node.parent == Some(owner.prim) && node.state.active && node.state.loaded).map(|node| node.prim)).collect();
    (!targets.is_empty()).then_some(targets)
}

pub(super) fn shared_asset_playback(world: &idtx_scene::bevy_ecs::world::World,
    entity: idtx_scene::bevy_ecs::entity::Entity, clip: &str) -> bool {
    clip == ASSET_TIMELINE && world.get::<PrimNode>(entity).is_some_and(|node|
        world.get_resource::<idtx_behavior::domains::ProtectedDomains>()
            .is_some_and(|domains| domains.contains_content(&node.path))) && asset_targets(world, entity).is_some()
}

fn asset_timeline(world: &idtx_scene::bevy_ecs::world::World, entity: idtx_scene::bevy_ecs::entity::Entity) -> Option<ClipPlayhead> {
    let targets = asset_targets(world, entity)?;
    let roots: Vec<_> = world.iter_entities().filter_map(|e| e.get::<PrimNode>()
        .filter(|node| targets.contains(&node.prim)).map(|node| node.path.as_str())).collect();
    let mut start = f64::INFINITY;
    let mut end = f64::NEG_INFINITY;
    for e in world.iter_entities() {
        if !e.get::<PrimNode>().is_some_and(|node| roots.iter().any(|root| playback::within(&node.path, root))) { continue; }
        if let Some(animation) = e.get::<idtx_scene::AnimatedAttribute>() {
            for track in &animation.tracks {
                if track.start_time_code.is_finite() && track.end_time_code.is_finite() && track.end_time_code > track.start_time_code {
                    start = start.min(track.start_time_code); end = end.max(track.end_time_code);
                }
            }
        }
    }
    if !start.is_finite() || !end.is_finite() || end <= start { return None; }
    if let Some(head) = world.get::<AnimClipPlayer>(entity).and_then(|player| player.playhead(ASSET_TIMELINE)) {
        if head.declaration.is_none() && head.targets == targets && head.start_time_code == start && head.end_time_code == end {
            return Some(head.clone());
        }
    }
    let rate = world.iter_entities().find_map(|e| e.get::<idtx_scene::StagePlayback>().map(|clock| clock.time_codes_per_second)).unwrap_or(24.0);
    Some(ClipPlayhead::new(ASSET_TIMELINE, start, end, rate).with_targets(targets).following())
}

#[derive(Debug, Default)]
pub(super) struct AnimationSamplingCache {
    revision: Option<(u64, idtx_usd::StageRevision)>,
    pub(super) global: (Vec<PrimId>, Vec<PrimId>, Vec<PrimId>),
    animated_parents: Vec<String>,
    targets: HashMap<Vec<PrimId>, std::sync::Arc<TargetSampling>>,
    owned_roots: Vec<PrimId>,
    owned: std::sync::Arc<HashSet<PrimId>>,
    released: HashSet<String>,
    #[cfg(test)]
    rebuilds: usize,
}

#[derive(Debug)]
struct TargetSampling {
    transforms_only: bool,
    poses_only: bool,
    animated_placement: bool,
}

#[cfg(feature = "collision-bvh")]
pub(super) fn collision_prims(projection: &idtx_usd::ViewportProjection) -> impl Iterator<Item = PrimId> + '_ {
    projection.transforms.iter().map(|r| r.prim)
        .chain(projection.bounds.iter().map(|r| r.prim))
        .chain(projection.skeleton_poses.iter().map(|r| r.skeleton))
}

#[cfg(all(test, feature = "authoring"))]
mod tests;

pub(super) fn operation(cmd: &PlaybackCommand) -> ClipTransport {
    match cmd.kind {
        PlaybackCommandKind::Play => ClipTransport::Play,
        PlaybackCommandKind::Pause => ClipTransport::Pause,
        PlaybackCommandKind::Stop => ClipTransport::Stop,
        PlaybackCommandKind::Seek => ClipTransport::Seek(f64::from(cmd.value)),
        PlaybackCommandKind::SetSpeed => ClipTransport::SetSpeed(f64::from(cmd.value)),
        PlaybackCommandKind::SetLooping => ClipTransport::SetLooping(cmd.value != 0.0),
        PlaybackCommandKind::Release => ClipTransport::Release,
    }
}

pub(super) fn apply_command(world: &mut idtx_scene::bevy_ecs::world::World, service: &StageService,
    cmd: &PlaybackCommand) -> Result<(), String>
{
    let result = apply_command_inner(world, service, cmd);
    record_outcome(world, cmd, 0, &result);
    result
}

pub(super) fn record_outcome(world: &mut idtx_scene::bevy_ecs::world::World, cmd: &PlaybackCommand,
    sequence: u64, result: &Result<(), String>) {
    if let Some(entity) = idtx_scene::bevy_ecs::entity::Entity::try_from_bits(cmd.target.to_bits()) {
        if let Some(mut player) = world.get_mut::<AnimClipPlayer>(entity) {
            if let Some(head) = player.playhead_mut(&cmd.clip) {
                head.last_command_sequence = sequence;
                head.last_command_applied = Some(result.is_ok());
                head.last_command_error = result.as_ref().err().cloned().unwrap_or_default();
            }
        }
    }
}

fn apply_command_inner(world: &mut idtx_scene::bevy_ecs::world::World, service: &StageService,
    cmd: &PlaybackCommand) -> Result<(), String> {
    let entity = idtx_scene::bevy_ecs::entity::Entity::try_from_bits(cmd.target.to_bits())
        .ok_or("invalid animation target")?;
    if cmd.clip == ASSET_TIMELINE {
        let head = asset_timeline(world, entity).ok_or("asset has no playable composed timeline")?;
        if world.get::<AnimClipPlayer>(entity).is_none() { world.entity_mut(entity).insert(AnimClipPlayer::new()); }
        world.get_mut::<AnimClipPlayer>(entity).expect("asset player").set_playhead(head);
    }
    let candidate = world.get::<AnimClipPlayer>(entity).and_then(|p| p.playhead(&cmd.clip))
        .ok_or_else(|| format!("missing animation player/clip {} on {:?}", cmd.clip, cmd.target))?;
    if world.get_resource::<idtx_behavior::domains::ProtectedDomains>().is_some_and(|domains| {
        world.get::<PrimNode>(entity).is_some_and(|node| domains.blocks_mutation(&node.path))
            || candidate.targets.iter().any(|prim| service.path_for(*prim).is_some_and(|path| domains.blocks_mutation(path)))
    }) && !(shared_asset_playback(world, entity, &cmd.clip) && candidate.declaration.is_none()
        && asset_targets(world, entity).as_ref() == Some(&candidate.targets)) {
        return Err("animation cannot modify an embedded mount or shared content".to_owned());
    }
    if matches!(cmd.kind, PlaybackCommandKind::Play | PlaybackCommandKind::Pause | PlaybackCommandKind::Seek) {
        if let Some(declaration) = &candidate.declaration {
            service.prepare_animation_clip(declaration).map_err(|e| e.to_string())?;
        }
    }
    playback::transport(world, entity, &cmd.clip, operation(cmd))
}

pub(super) fn status_json(world: &idtx_scene::bevy_ecs::world::World,
    entity: idtx_scene::bevy_ecs::entity::Entity, label: &str) -> Option<Vec<u8>>
{
    let asset;
    let head = if label == ASSET_TIMELINE { asset = asset_timeline(world, entity)?; &asset }
        else { world.get::<AnimClipPlayer>(entity)?.playhead(label)? };
    let declaration = head.declaration.as_ref();
    let state = if !head.error.is_empty() { "invalid" } else if !head.independent { "following" }
        else if head.playing { "playing" } else if head.completed { "completed" }
        else if head.stopped { "stopped" } else { "paused" };
    let finite = |v: f64| if v.is_finite() { v } else { 0.0 };
    serde_json::to_vec(&serde_json::json!({
        "owner": world.get::<PrimNode>(entity).map_or("", |n| n.path.as_str()),
        "clip": head.clip, "channel": declaration.map_or("body", |d| d.channel.as_str()),
        "source": effective_source(world, head), "state": state,
        "error": head.error, "current": finite(head.current_time_code),
        "start": finite(head.start_time_code), "end": finite(head.end_time_code),
        "time_codes_per_second": finite(head.time_codes_per_second),
        "speed": finite(head.speed), "looping": head.looping, "independent": head.independent,
        "run_id": head.run_id,
        "last_command_sequence": head.last_command_sequence,
        "last_command_applied": head.last_command_applied,
        "last_command_error": head.last_command_error,
    })).ok()
}

fn effective_source(world: &idtx_scene::bevy_ecs::world::World, head: &ClipPlayhead) -> String {
    let roots: Vec<_> = world.iter_entities().filter_map(|e| e.get::<PrimNode>()
        .filter(|n| head.targets.contains(&n.prim)).map(|n| n.path.as_str())).collect();
    let source = world.iter_entities().find_map(|e| {
        let node = e.get::<PrimNode>()?;
        if !roots.iter().any(|r| playback::within(&node.path, r)) { return None; }
        e.get::<idtx_scene::SkeletonPoseComp>()?.record.animation_source
    });
    source.and_then(|source| world.iter_entities().find_map(|e| e.get::<PrimNode>()
        .filter(|n| n.prim == source).map(|n| n.path.clone()))).unwrap_or_default()
}

impl StudioSession {
    pub(super) fn refresh_animation_sampling(&mut self) {
        let revision = (self.topology_generation, self.service.revision());
        if self.animation_sampling.revision == Some(revision) { return; }
        let mut global = idtx_scene::animation::classify_animated_prim_ids(self.hydrator.world_mut());
        global.0.retain(|&id| {
            if self.hydrator.has_curve_under(id) { global.2.push(id); false } else { true }
        });
        let world = self.hydrator.world_mut();
        let animated_parents = world.query::<(&PrimNode, &idtx_scene::AnimatedAttribute)>()
            .iter(world).map(|(node, _)| node.path.clone()).collect();
        self.animation_sampling = AnimationSamplingCache {
            revision: Some(revision), global, animated_parents,
            #[cfg(test)]
            rebuilds: self.animation_sampling.rebuilds + 1,
            ..Default::default()
        };
    }

    fn clip_target_sampling(&mut self, targets: &[PrimId]) -> std::sync::Arc<TargetSampling> {
        self.refresh_animation_sampling();
        if let Some(info) = self.animation_sampling.targets.get(targets) { return info.clone(); }
        let roots: Vec<_> = targets.iter().filter_map(|id| self.service.path_for(*id)).collect();
        let mut info = TargetSampling { transforms_only: true, poses_only: true,
            animated_placement: roots.iter().any(|root| self.animation_sampling.animated_parents.iter()
                .any(|parent| *root != parent && playback::within(root, parent))) };
        let world = self.hydrator.world();
        let mut seen = HashSet::new();
        let mut has_skeleton = false;
        for root in roots {
            for entity in self.hydrator.subtree_entities(root) {
                let Some(node) = world.get::<PrimNode>(entity) else { continue };
                if !seen.insert(node.prim) { continue; }
                has_skeleton |= world.get::<idtx_scene::SkeletonPoseComp>(entity).is_some();
                info.transforms_only &= world.get::<idtx_scene::SkeletonPoseComp>(entity).is_none()
                    && world.get::<idtx_scene::CurveComp>(entity).is_none()
                    && world.get::<idtx_scene::AnimatedAttribute>(entity).is_none_or(|a| a.tracks.iter().all(|t|
                        matches!(&t.target, idtx_scene::TrackTarget::Attribute { attr_name } if attr_name.starts_with("xformOp:"))));
                info.poses_only &= world.get::<idtx_scene::SkinBindingComp>(entity)
                    .is_none_or(|s| s.record.execution == idtx_usd::SkinningExecution::GpuClassicLinear)
                    && world.get::<idtx_scene::AnimatedAttribute>(entity).is_none_or(|a| a.tracks.iter().all(|t|
                        match &t.target {
                            idtx_scene::TrackTarget::Attribute { attr_name } => match attr_name.as_str() {
                                "rotations" | "translations" | "scales" => node.type_name == "SkelAnimation",
                                "extent" => node.type_name == "SkelRoot" || world.get::<idtx_scene::SkinBindingComp>(entity).is_some(),
                                _ => false,
                            },
                            _ => false,
                        }));
            }
        }
        // A timeline can use the skeleton's existing USD animation binding; an
        // explicit clip source is only a source-selection override. Require an
        // actual skeleton so an extent-only rigid target is not misclassified.
        info.poses_only &= has_skeleton;
        let info = std::sync::Arc::new(info);
        self.animation_sampling.targets.insert(targets.to_vec(), info.clone());
        info
    }

    pub(super) fn clip_owned_prims(&mut self) -> std::sync::Arc<HashSet<PrimId>> {
        self.refresh_animation_sampling();
        let world = self.hydrator.world_mut();
        let mut roots: Vec<_> = world.query::<&AnimClipPlayer>().iter(world)
            .flat_map(|p| p.playheads.iter().filter(|h| h.independent && h.error.is_empty() && h.has_range())
                .flat_map(|h| h.targets.iter().copied())).collect();
        roots.sort_unstable_by_key(|id| (id.generation().get(), id.slot()));
        roots.dedup();
        if roots != self.animation_sampling.owned_roots {
            // Keep only the current ownership union; caching every possible
            // combination of active heads would grow across transport changes.
            let prims = roots.iter().filter_map(|id| self.service.path_for(*id))
                .flat_map(|path| self.hydrator.subtree_entities(path))
                .filter_map(|entity| self.hydrator.world().get::<PrimNode>(entity).map(|node| node.prim)).collect();
            self.animation_sampling.owned = std::sync::Arc::new(prims);
            self.animation_sampling.owned_roots = roots;
        }
        self.animation_sampling.owned.clone()
    }

    pub fn clip_effective_source(&self, owner: &str, clip: &str) -> String {
        self.clip_player_state(owner).iter().find(|h| h.clip == clip)
            .map(|h| effective_source(self.hydrator.world(), h)).unwrap_or_default()
    }
    pub fn control_clip(&mut self, owner: &str, clip: &str, op: ClipTransport) -> Result<(), String> {
        let (kind, value) = match op {
            ClipTransport::Play => (PlaybackCommandKind::Play, 0.0),
            ClipTransport::Pause => (PlaybackCommandKind::Pause, 0.0),
            ClipTransport::Stop => (PlaybackCommandKind::Stop, 0.0),
            ClipTransport::Release => (PlaybackCommandKind::Release, 0.0),
            ClipTransport::Seek(v) => (PlaybackCommandKind::Seek, v as f32),
            ClipTransport::SetSpeed(v) => (PlaybackCommandKind::SetSpeed, v as f32),
            ClipTransport::SetLooping(v) => (PlaybackCommandKind::SetLooping, if v { 1.0 } else { 0.0 }),
        };
        if !value.is_finite() { return Err("transport value exceeds finite f32 range".into()); }
        self.clip_command(owner, clip, kind, value)
    }

    #[cfg(feature = "authoring")]
    pub fn author_animation_clip(&mut self, clip: &idtx_usd::AnimationClip, remove: bool) -> Result<(), SessionError> {
        use idtx_usd::{PropertyValue as V, StructuralCommand};
        if clip.name.is_empty() || clip.name.len() > 256 || !clip.name.chars().enumerate().all(|(i, c)| c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
            || (!remove && (!clip.start.is_finite() || !clip.end.is_finite() || clip.end <= clip.start || !clip.speed.is_finite())) {
            return Err(StageError::OpenUsd("clip requires an identifier, finite speed and nonempty range".into()).into());
        }
        let prim = self.service.prim_at_path(&clip.owner).ok_or_else(|| StageError::UnknownPath(clip.owner.clone()))?;
        let mut names: Vec<_> = self.service.animation_clips(&clip.owner)?.into_iter().map(|c| c.name).filter(|n| !n.is_empty()).collect();
        names.retain(|n| n != &clip.name);
        let before = self.root_layer_snapshot()?;
        let result = (|| -> Result<(), SessionError> {
            if !remove {
                names.push(clip.name.clone());
                let prefix = format!("idtx:animation:{}:", clip.name);
                for (property, value) in [("start", V::TimeCode(clip.start)), ("end", V::TimeCode(clip.end)),
                    ("speed", V::F64(clip.speed)), ("loop", V::Bool(clip.looping)),
                    ("autoPlay", V::Bool(clip.autoplay)), ("channel", V::Token(clip.channel.clone()))] {
                    self.service.apply_structural_command(&StructuralCommand::SetProperty {
                        prim, property: format!("{prefix}{property}"), value,
                    })?;
                }
                self.service.set_relationship_targets(&clip.owner, &format!("{prefix}targets"), &clip.targets)?;
                self.service.set_relationship_targets(&clip.owner, &format!("{prefix}source"),
                    &if clip.source.is_empty() { Vec::new() } else { vec![clip.source.clone()] })?;
            }
            for (property, value) in [(idtx_usd::ANIMATION_VERSION, V::Int(1)), (idtx_usd::ANIMATION_CLIP_NAMES, V::TokenArray(names))] {
                self.service.apply_structural_command(&StructuralCommand::SetProperty { prim, property: property.to_owned(), value })?;
            }
            self.tick()?;
            playback::reconcile(self.hydrator.world_mut(), &self.service)?;
            Ok(())
        })();
        if result.is_err() {
            let after = self.root_layer_snapshot()?;
            self.apply_root_layer_delta(&after, &before)?;
        }
        result
    }

    /// Same addressed controller used by behavior commands and Conductor preview.
    pub fn clip_command(&mut self, owner: &str, clip: &str, kind: PlaybackCommandKind, value: f32) -> Result<(), String> {
        playback::reconcile(self.hydrator.world_mut(), &self.service).map_err(|e| e.to_string())?;
        let entity = self.hydrator.world().iter_entities().find(|e| e.get::<PrimNode>().is_some_and(|n| n.path == owner))
            .map(|e| e.id()).ok_or_else(|| format!("missing playback owner {owner}"))?;
        let command = PlaybackCommand { target: idtx_behavior::entity_to_wire(entity), clip: clip.to_owned(), kind, value };
        apply_command(self.hydrator.world_mut(), &self.service, &command)?;
        if kind == PlaybackCommandKind::Release {
            let head = self.hydrator.world().get::<AnimClipPlayer>(entity).and_then(|p| p.playhead(clip)).cloned();
            if let Some(head) = head {
                if let Some(d) = &head.declaration { self.service.release_animation_clip(&d.key()).map_err(|e| e.to_string())?; }
                let tc = self.animation_state().1.map_or(0.0, |c| c.current_time_code);
                if !head.targets.is_empty() {
                    let mut projection = self.service.sample_viewport_roots(tc, &head.targets).map_err(|e| e.to_string())?;
                    let owned = self.clip_owned_prims();
                    projection.exclude_prims(&owned);
                    self.hydrator.apply_viewport_projection(&projection).map_err(|e| e.to_string())?;
                    self.snapshot_dirty = true;
                }
            }
        }
        Ok(())
    }

    pub fn clip_player_state(&self, owner: &str) -> Vec<ClipPlayhead> {
        self.hydrator.world().iter_entities().find(|e| e.get::<PrimNode>().is_some_and(|n| n.path == owner))
            .and_then(|e| e.get::<AnimClipPlayer>()).map_or_else(Vec::new, |p| p.playheads.clone())
    }

    pub(super) fn tick_authored_clip_animation(&mut self, dt: f64) -> Result<(), SessionError> {
        playback::reconcile(self.hydrator.world_mut(), &self.service)?;
        {
            let world = self.hydrator.world_mut();
            if world.query::<&AnimClipPlayer>().iter(world).next().is_none()
                && world.get_resource::<playback::ClipRestoreTargets>().is_none_or(|r| r.0.is_empty())
                && world.get_resource::<playback::ClipEvents>().is_none_or(|r| r.0.is_empty()) {
                return Ok(());
            }
        }
        self.refresh_animation_sampling();
        let playing = self.play_state == PlayState::Playing;
        let mut autoplay = Vec::new();
        {
            let world = self.hydrator.world_mut();
            let mut q = world.query::<(idtx_scene::bevy_ecs::entity::Entity, &mut AnimClipPlayer)>();
            for (entity, mut player) in q.iter_mut(world) {
                for head in &mut player.playheads {
                    if playing && !head.autoplay_started && head.error.is_empty()
                        && head.declaration.as_ref().is_some_and(|d| d.autoplay) {
                        head.autoplay_started = true;
                        autoplay.push(PlaybackCommand { target: idtx_behavior::entity_to_wire(entity), clip: head.clip.clone(),
                            kind: PlaybackCommandKind::Play, value: 0.0 });
                    }
                }
            }
        }
        for command in autoplay {
            if let Err(error) = apply_command(self.hydrator.world_mut(), &self.service, &command) {
                tracing::warn!(%error, "animation autoplay failed");
            }
        }
        #[cfg(feature = "collision-bvh")]
        let mut collision_scope = HashSet::new();
        let restore = self.hydrator.world_mut().get_resource_mut::<playback::ClipRestoreTargets>()
            .map(|mut r| std::mem::take(&mut r.0)).unwrap_or_default();
        let mut restore: Vec<_> = restore.into_iter().filter(|id| self.service.path_for(*id)
            .is_some_and(|p| self.service.prim_at_path(p) == Some(*id))).collect();
        let mut seen = HashSet::new();
        restore.retain(|id| seen.insert(*id));
        if !restore.is_empty() {
            let tc = behavior::stage_time_code(self.hydrator.world(), self.pseudo_root);
            let mut projection = self.service.sample_viewport_roots(tc, &restore)?;
            projection.exclude_prims(&self.clip_owned_prims());
            self.hydrator.apply_animation_projection(&projection)?;
            #[cfg(feature = "collision-bvh")]
            collision_scope.extend(collision_prims(&projection));
            self.snapshot_dirty = true;
        }
        let world = self.hydrator.world_mut();
        let mut keys = HashSet::new();
        for player in world.query::<&AnimClipPlayer>().iter(world) {
            for head in &player.playheads {
                if let Some(d) = &head.declaration {
                    let key = d.key();
                    keys.insert(key.clone());
                    if head.independent { self.animation_sampling.released.remove(&key); }
                    else if self.animation_sampling.released.insert(key.clone()) { self.service.release_animation_clip(&key)?; }
                }
            }
        }
        self.animation_sampling.released.retain(|key| keys.contains(key));
        idtx_scene::tick_clip_players(self.hydrator.world_mut(), dt);
        let placement_tc = behavior::stage_time_code(self.hydrator.world(), self.pseudo_root);
        let world = self.hydrator.world_mut();
        let requests: Vec<_> = world.query::<(idtx_scene::bevy_ecs::entity::Entity, &AnimClipPlayer)>().iter(world)
            .flat_map(|(entity, p)| p.playheads.iter().filter(|h| h.independent && h.error.is_empty()
                && h.has_range() && !h.targets.is_empty()).map(move |h| (entity, h.clone()))).collect();
        for (entity, head) in requests {
            if self.hydrator.world().get_resource::<idtx_behavior::domains::ProtectedDomains>()
                .is_some_and(|domains| head.targets.iter().any(|prim| self.service.path_for(*prim)
                    .is_some_and(|path| domains.blocks_mutation(path))))
                && !(shared_asset_playback(self.hydrator.world(), entity, &head.clip)
                    && head.declaration.is_none() && asset_targets(self.hydrator.world(), entity).as_ref() == Some(&head.targets)) {
                if let Some(mut player) = self.hydrator.world_mut().get_mut::<AnimClipPlayer>(entity)
                    && let Some(current) = player.playhead_mut(&head.clip) { current.release(); }
                continue;
            }
            let info = self.clip_target_sampling(&head.targets);
            if !head.sample_pending() && !(head.last_placement_time_code != placement_tc && info.animated_placement) { continue; }
            let transforms_only = !head.needs_initial_sample && head.declaration.as_ref().is_some_and(|d| d.source.is_empty())
                && info.transforms_only;
            let poses_only = !head.needs_initial_sample && head.declaration.is_some()
                && info.poses_only;
            let sample = if let Some(d) = &head.declaration {
                if transforms_only { self.service.sample_animation_clip_transforms(d, head.current_time_code, placement_tc) }
                else { self.service.sample_animation_clip_with_placement(d, head.current_time_code, placement_tc, poses_only) }
            } else { self.service.sample_viewport_roots(head.current_time_code, &head.targets) };
            match sample {
                Ok(projection) => {
                    #[cfg(feature = "collision-bvh")]
                    collision_scope.extend(collision_prims(&projection));
                    for diagnostic in &projection.diagnostics {
                        if !self.diagnostics.contains(diagnostic) {
                            tracing::warn!(clip = %head.clip, %diagnostic, "native animation diagnostic");
                            self.diagnostics.push(diagnostic.clone());
                        }
                    }
                    if transforms_only {
                        let patches = self.hydrator.apply_transform_samples(&projection.transforms)?;
                        self.snapshot_dirty |= self.hydrator.apply_animation_visibility(&projection)?;
                        self.merge_transform_patches(patches);
                        if self.last_snapshot.is_none() { self.snapshot_dirty = true; }
                    } else if poses_only {
                        // Placement can move rigid children alongside the skeleton.
                        // GPU-skinned render meshes already carry world space in
                        // their palette; only their ECS transforms need updating.
                        let mut patches = self.hydrator.apply_transform_samples(&projection.transforms)?;
                        patches.retain(|(path, _)| self.hydrator.entity_for_path(path)
                            .and_then(|e| self.hydrator.world().get::<idtx_scene::SkinBindingComp>(e))
                            .is_none_or(|skin| skin.record.execution != idtx_usd::SkinningExecution::GpuClassicLinear));
                        self.merge_transform_patches(patches);
                        self.hydrator.apply_skeleton_poses(&projection)?;
                        self.snapshot_dirty |= self.hydrator.apply_animation_visibility(&projection)?;
                        if self.last_snapshot.is_some() { self.snapshot_skeleton_dirty = true; } else { self.snapshot_dirty = true; }
                    } else {
                        self.hydrator.apply_animation_projection(&projection)?;
                        // Source selection can change the execution mode (e.g.
                        // GPU linear -> CPU/rest fallback). Classify the sampled
                        // binding on the next frame, not the previous source.
                        self.animation_sampling.targets.remove(&head.targets);
                        self.snapshot_dirty = true;
                        self.snapshot_transform_patches = None;
                    }
                    if let Some(mut player) = self.hydrator.world_mut().get_mut::<AnimClipPlayer>(entity) {
                        if let Some(current) = player.playhead_mut(&head.clip) { current.mark_sampled(); current.last_placement_time_code = placement_tc; }
                    }
                }
                Err(error) => {
                    tracing::warn!(clip = %head.clip, %error, "animation sample failed");
                    if let Some(d) = &head.declaration { self.service.release_animation_clip(&d.key())?; }
                    let mut event = playback::ClipEvent::new(entity, &head, "animation.failed");
                    event.detail = error.to_string();
                    if let Some(mut player) = self.hydrator.world_mut().get_mut::<AnimClipPlayer>(entity) {
                        if let Some(current) = player.playhead_mut(&head.clip) { current.error = error.to_string(); current.release(); }
                    }
                    let world = self.hydrator.world_mut();
                    playback::queue_restore(world, head.targets);
                    playback::queue_event(world, event);
                }
            }
        }
        // Each clip has updated its own bounds. Refit their union once, including
        // rigid accessories whose placement rode a palette-only sample.
        #[cfg(feature = "collision-bvh")]
        self.refit_animation_collision_bvh(&collision_scope);
        if let Some(mut events) = self.hydrator.world_mut().get_resource_mut::<playback::ClipEvents>() {
            let pending = std::mem::take(&mut events.0);
            for event in pending {
                let payload = serde_json::to_vec(&serde_json::json!({"owner":event.owner.to_bits(), "clip":event.clip, "channel":event.channel,
                    "run_id":event.run_id, "error":event.detail})).unwrap_or_default();
                if let Err(error) = self.behaviors.post_playback_event(idtx_behavior::entity_to_wire(event.owner), None, event.name, &payload) {
                    tracing::debug!(?error, "playback event queue full; status remains queryable");
                }
            }
        }
        Ok(())
    }

    pub(super) fn reset_animation_players(&mut self) {
        let mut restore = Vec::new();
        let world = self.hydrator.world_mut();
        let mut q = world.query::<&mut AnimClipPlayer>();
        for mut player in q.iter_mut(world) {
            for head in &mut player.playheads {
                playback::release_head(head, &mut restore);
                head.stop(); head.autoplay_started = false;
                if let Some(d) = &head.declaration { let _ = self.service.release_animation_clip(&d.key()); }
            }
        }
        playback::queue_restore(world, restore);
    }
}
