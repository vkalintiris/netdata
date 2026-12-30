// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of one dimension: its models, the last values, and whether its anomalies still count.
//!
//! There are millions of dimensions, so everything is inline but the models, and one lock guards it all.
//!
//! C: `ml_dimension_t`, `ml_dimension_predict()` and `ml_dimension_update_models_locked()` in `ml/ml.cc`.

use nd_ml_core::{MAX_PREDICT_VALUES, Model};
use parking_lot::Mutex;

use crate::{Counts, MlConfig, MlHost};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Status {
    #[default]
    Untrained,
    Trained,
    /// Anomalous so often that further anomalies are not reported, until the next model.
    Silenced,
}

#[derive(Debug, Default)]
struct State {
    /// The last raw values, oldest at `head` once full.
    ring: [f64; MAX_PREDICT_VALUES],
    /// Oldest first.
    models: Vec<Model>,
    /// Samples judged, and anomalous ones, since the last model.
    window_counter: u32,
    anomaly_counter: u32,
    /// Changes on each reset, so that a training that started before it installs nothing.
    generation: u32,
    head: u8,
    count: u8,
    status: Status,
    /// The chart is not excluded from training.
    enabled: bool,
    /// A different value was seen since the last model. Constant dimensions are not trained.
    variable: bool,
    training: bool,
    /// The child that collects this dimension sends its models.
    downstream: bool,
    /// The training queue holds this dimension.
    queued: bool,
    /// The line of dimensions without a model holds this one.
    awaiting: bool,
    /// When the line trained it last, on the trainer's clock. 0 for never.
    line_trained: u32,
    /// ml.db was asked for the models.
    asked: bool,
    /// ml.db could not be asked for the models.
    load_failed: bool,
}

/// The state of a dimension, for the ML slot of the model.
#[derive(Debug)]
pub struct MlDimension(Mutex<State>);

/// What training may do with a queued dimension.
pub(crate) enum Claim {
    /// The generation to give back with the model.
    Train(u32),
    /// The child sends the models: take it out of the queue.
    Drop,
    /// Nothing to do now: keep it queued.
    Keep,
    /// The line of those without a model has it: keep it queued, and take no time.
    Skip,
}

impl State {
    fn finalize(&mut self) {
        self.variable = false;
        self.status = Status::Trained;
        self.clear_counters();
    }

    fn clear_counters(&mut self) {
        self.window_counter = 0;
        self.anomaly_counter = 0;
    }

    fn install(&mut self, model: Model, max: usize) {
        if self.models.len() < max {
            // models arrive hours apart: growing by one costs little and keeps young dimensions small
            self.models.reserve_exact(1);
            self.models.push(model);
            return;
        }
        // Two recent models that overlap the new one are merged by keeping only the new one, so that the older
        // models reach further back in time. Else the oldest is forgotten.
        if max > 2
            && let [.., previous, last] = self.models.as_slice()
            && previous.after < last.before
            && previous.before > model.after
        {
            if let Some(last) = self.models.last_mut() {
                *last = model;
            }
        } else {
            self.models.rotate_left(1);
            if let Some(last) = self.models.last_mut() {
                *last = model;
            }
        }
    }

    fn counts(&self, anomalous: bool) -> Counts {
        let mut counts = Counts {
            bytes: self.memory(),
            ..Counts::default()
        };
        if !self.enabled {
            counts.disabled = 1;
            return counts;
        }
        counts.enabled = 1;
        counts.with_model = u32::from(!self.models.is_empty());
        if !self.variable {
            counts.constant = 1;
            counts.trained = 1;
            counts.normal = 1;
            return counts;
        }
        counts.variable = 1;
        match self.status {
            Status::Untrained => {
                counts.untrained = 1;
                return counts;
            }
            Status::Trained => counts.trained = 1,
            Status::Silenced => {
                counts.trained = 1;
                counts.silenced = 1;
            }
        }
        counts.anomalous = u32::from(anomalous);
        counts.normal = u32::from(!anomalous);
        counts
    }

    fn memory(&self) -> u64 {
        (size_of::<MlDimension>() + self.models.capacity() * size_of::<Model>()) as u64
    }

    /// Whether the value is anomalous, and how many models were asked.
    fn predict(&mut self, config: &MlConfig, update_every: u32, value: Option<f64>) -> (bool, u32) {
        if !self.enabled {
            return (false, 0);
        }
        let (Some(value), Some(shape)) = (value, config.shape(update_every)) else {
            // a gap breaks the series
            self.head = 0;
            self.count = 0;
            return (false, 0);
        };

        let needed = shape.required_values();
        let (count, head) = (usize::from(self.count), usize::from(self.head));
        // the number of values changes with `update every`: a wrapped ring of another size cannot be read
        if (count > 0 && head >= count) || (count != needed && head != 0) || count > needed {
            self.head = 0;
            self.count = 0;
        }

        if usize::from(self.count) < needed {
            if let Some(slot) = self.ring.get_mut(usize::from(self.count)) {
                *slot = value;
                self.count += 1;
            }
            return (false, 0);
        }

        let Some(ring) = self.ring.get_mut(..needed) else {
            return (false, 0);
        };
        let head = usize::from(self.head);
        let same = ring.get((head + needed - 1) % needed) == Some(&value);
        if let Some(slot) = ring.get_mut(head) {
            *slot = value;
        }
        let head = (head + 1) % needed;
        self.head = head as u8;
        if !same {
            self.variable = true;
        }
        if self.status == Status::Silenced {
            return (false, 0);
        }
        self.window_counter = self.window_counter.saturating_add(1);
        if self.models.is_empty() {
            return (false, 0);
        }

        let mut values = [0.0; MAX_PREDICT_VALUES];
        let Some(values) = values.get_mut(..needed) else {
            return (false, 0);
        };
        let (older, newer) = ring.split_at(head);
        for (out, value) in values.iter_mut().zip(newer.iter().chain(older)) {
            *out = *value;
        }
        let Some(sample) = shape.prediction_sample(values) else {
            return (false, 0);
        };

        // Anomalous only when every model that can judge says so; one that does not ends the search.
        let threshold = 100.0 * config.dimension_score_threshold;
        let mut consulted = 0;
        let mut agreed = false;
        for model in &self.models {
            consulted += 1;
            match model.score(&sample) {
                None => {}
                Some(score) if score < threshold => return (false, consulted),
                Some(_) => agreed = true,
            }
        }

        self.anomaly_counter = self.anomaly_counter.saturating_add(u32::from(agreed));
        if self.anomaly_counter >= config.suppression_threshold
            && self.window_counter >= config.suppression_window
        {
            self.status = Status::Silenced;
        }
        (agreed, consulted)
    }
}

impl MlDimension {
    /// `enabled` is [`MlConfig::chart_enabled`] of the chart's name.
    pub fn new(enabled: bool) -> Self {
        Self(Mutex::new(State {
            enabled,
            ..State::default()
        }))
    }

    /// Judges a collected value, or a gap (`None`), and says what the dimension counts as.
    pub(crate) fn predict(
        &self,
        config: &MlConfig,
        update_every: u32,
        value: Option<f64>,
    ) -> (bool, Counts) {
        let mut state = self.0.lock();
        let (anomalous, consulted) = state.predict(config, update_every, value);
        let mut counts = state.counts(anomalous);
        counts.consulted = u64::from(consulted);
        (anomalous, counts)
    }

    /// What the dimension counts as when the child decided. The child judged it, so an anomaly counts, although
    /// this side never saw the value change.
    pub(crate) fn received(&self, anomalous: bool) -> Counts {
        let state = self.0.lock();
        let mut counts = state.counts(anomalous);
        if anomalous && state.enabled && !state.variable {
            (counts.constant, counts.variable) = (0, 1);
            (counts.normal, counts.anomalous) = (0, 1);
        }
        counts
    }

    /// Forgets everything, for a host that stops. A queued dimension stays queued.
    pub fn reset(&self) {
        let mut state = self.0.lock();
        *state = State {
            enabled: state.enabled,
            queued: state.queued,
            // what is stored is not read again; the place in line and its pauses end here
            asked: state.asked,
            training: state.training,
            generation: state.generation.wrapping_add(1),
            ..State::default()
        };
    }

    /// Whether to put the dimension into the training queue now.
    pub(crate) fn claim_for_queue(&self) -> bool {
        let mut state = self.0.lock();
        let claim =
            state.enabled && !state.queued && (!state.downstream || state.models.is_empty());
        state.queued |= claim;
        claim
    }

    /// Puts the dimension into the line of those without a model, unless it is there or has one. The generation
    /// names the place.
    pub(crate) fn claim_first(&self) -> Option<u32> {
        let mut state = self.0.lock();
        let claim = state.enabled && state.models.is_empty() && !state.awaiting;
        state.awaiting |= claim;
        claim.then_some(state.generation)
    }

    /// Whether the place of `generation` stays in that line: it ends with a model, and with a reset.
    pub(crate) fn stays_in_line(&self, generation: u32) -> bool {
        let mut state = self.0.lock();
        if state.generation != generation {
            return false;
        }
        state.awaiting = state.enabled && state.models.is_empty();
        state.awaiting
    }

    /// The claim of the line. It leaves the place in the passes alone.
    pub(crate) fn claim_from_line(&self) -> Option<u32> {
        let mut state = self.0.lock();
        let claim = !state.downstream && state.variable && !state.training;
        state.training |= claim;
        claim.then_some(state.generation)
    }

    /// The line has given it a model at `at`, on the trainer's clock.
    pub(crate) fn trained_from_line(&self, at: u32) {
        self.0.lock().line_trained = at;
    }

    /// What the line trained after `recent` is left out.
    pub(crate) fn claim_for_training(&self, recent: u32) -> Claim {
        let mut state = self.0.lock();
        if state.downstream {
            state.queued = false;
            return Claim::Drop;
        }
        let of_line = state.awaiting && state.models.is_empty() && state.variable;
        if state.line_trained > recent || of_line {
            return Claim::Skip;
        }
        if !state.variable || state.training {
            return Claim::Keep;
        }
        state.training = true;
        Claim::Train(state.generation)
    }

    /// The samples could not be had. The old models stay.
    pub(crate) fn training_failed(&self) {
        let mut state = self.0.lock();
        state.variable = false;
        state.clear_counters();
        state.training = false;
    }

    /// The samples give no model.
    pub(crate) fn training_gave_nothing(&self) {
        let mut state = self.0.lock();
        state.finalize();
        state.training = false;
    }

    /// Installs a model trained here, unless the host stopped or a child sent one meanwhile. `publish` runs under
    /// the lock, so that two models of a dimension are written and sent in the order they were installed: it must
    /// only queue them.
    pub(crate) fn install_trained(
        &self,
        config: &MlConfig,
        host: &MlHost,
        generation: u32,
        model: Model,
        publish: impl FnOnce(),
    ) -> bool {
        let mut state = self.0.lock();
        state.training = false;
        if !host.running() || state.generation != generation || state.downstream {
            return false;
        }
        state.install(model, config.models_per_dimension as usize);
        state.finalize();
        publish();
        true
    }

    /// Installs a model a child sent. One that is here already, or not newer than the newest, is refused: models
    /// can travel in circles between parents.
    pub(crate) fn install_received(
        &self,
        config: &MlConfig,
        host: &MlHost,
        model: Model,
        publish: impl FnOnce(),
    ) -> bool {
        let mut state = self.0.lock();
        let known = state
            .models
            .iter()
            .any(|m| m.after == model.after && m.before == model.before);
        let older = state
            .models
            .last()
            .is_some_and(|m| model.before <= m.before);
        if !host.running() || known || older {
            return false;
        }
        state.downstream = true;
        state.install(model, config.models_per_dimension as usize);
        state.finalize();
        publish();
        true
    }

    /// Whether models of ml.db are wanted: only for a dimension that is judged and has none.
    pub(crate) fn wants_stored_models(&self) -> bool {
        let state = self.0.lock();
        state.enabled && state.models.is_empty()
    }

    /// ml.db was asked, and whether it failed to answer.
    pub(crate) fn asked(&self, failed: bool) {
        let mut state = self.0.lock();
        state.asked = true;
        state.load_failed = failed;
    }

    /// Whether to ask ml.db before a training: it was not asked yet, or did not answer. Not when a model was
    /// installed meanwhile.
    pub(crate) fn wants_load(&self) -> bool {
        let state = self.0.lock();
        (!state.asked || state.load_failed) && state.models.is_empty()
    }

    /// Takes what ml.db holds, oldest first, unless a model was installed while it was asked.
    pub(crate) fn install_stored(&self, mut models: Vec<Model>) {
        models.shrink_to_fit();
        let mut state = self.0.lock();
        if state.models.is_empty() && !models.is_empty() {
            state.models = models;
            state.status = Status::Trained;
        }
    }

    /// The models, oldest first.
    pub fn models(&self) -> Vec<Model> {
        self.0.lock().models.clone()
    }

    /// Bytes of the state and its models.
    pub fn memory(&self) -> u64 {
        self.0.lock().memory()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(after: u32, before: u32) -> Model {
        Model {
            after,
            before,
            ..Model::default()
        }
    }

    fn spans(state: &State) -> Vec<(u32, u32)> {
        state.models.iter().map(|m| (m.after, m.before)).collect()
    }

    #[test]
    fn the_oldest_is_forgotten_and_overlapping_recent_ones_merge() {
        let mut state = State::default();
        for at in 0..3 {
            state.install(model(at * 10, at * 10 + 10), 3);
        }
        // the two newest do not overlap: the oldest goes
        state.install(model(30, 40), 3);
        assert_eq!(spans(&state), [(10, 20), (20, 30), (30, 40)]);
        // the one before the newest overlaps both the newest and the new model: the newest goes
        state.models = vec![model(0, 50), model(10, 70), model(20, 80)];
        state.install(model(40, 90), 3);
        assert_eq!(spans(&state), [(0, 50), (10, 70), (40, 90)]);
        // with two models or fewer nothing merges
        let mut state = State::default();
        for at in 0..3 {
            state.install(model(at, at + 100), 2);
        }
        assert_eq!(spans(&state), [(1, 101), (2, 102)]);
    }
}
