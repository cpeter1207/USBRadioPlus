//! ASL3 link-audio processing prepared outside the audiohook callback.

use std::ffi::CString;
use std::fmt;

use usbradioplus_asl3::{ExactRateGraph, LinkError, PreparedLink};
use usbradioplus_core::{
    ChainRole, GraphDescriptionError, GraphDescriptionFactory, ProcessingChain,
};
use usbradioplus_ffmpeg::{GraphError, GraphProvider, PreparedGraph};
use usbradioplus_runtime::PeakGuard;

const GRAPH_WARMUP_BLOCKS: usize = 8;

/// Failure to prepare one negotiated-rate ASL3 link processor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinkPreparationError {
    /// Only the link processing profile is valid at this boundary.
    IncorrectRole,
    /// The configured graph could not be described.
    Description(GraphDescriptionError),
    /// The graph text contained an interior NUL byte.
    InvalidDescription,
    /// The external FFmpeg adapter rejected preparation or warm-up.
    Graph(GraphError),
    /// The link audiohook bounds were invalid.
    Link(LinkError),
}

impl fmt::Display for LinkPreparationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncorrectRole => formatter.write_str("processing profile is not a link profile"),
            Self::Description(error) => write!(formatter, "link graph description failed: {error}"),
            Self::InvalidDescription => formatter.write_str("link graph contains a NUL byte"),
            Self::Graph(error) => write!(formatter, "link graph preparation failed: {error}"),
            Self::Link(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for LinkPreparationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::IncorrectRole | Self::InvalidDescription => None,
            Self::Description(error) => Some(error),
            Self::Graph(error) => Some(error),
            Self::Link(error) => Some(error),
        }
    }
}

impl From<GraphDescriptionError> for LinkPreparationError {
    fn from(error: GraphDescriptionError) -> Self {
        Self::Description(error)
    }
}

impl From<GraphError> for LinkPreparationError {
    fn from(error: GraphError) -> Self {
        Self::Graph(error)
    }
}

impl From<LinkError> for LinkPreparationError {
    fn from(error: LinkError) -> Self {
        Self::Link(error)
    }
}

/// Reusable control-plane factory for Asterisk link audiohooks.
#[derive(Clone)]
pub struct LinkProcessingFactory {
    descriptions: GraphDescriptionFactory,
    provider: GraphProvider,
}

impl LinkProcessingFactory {
    /// Reuse validated graph configuration without repeating plug-in path validation.
    pub fn new(provider: GraphProvider, descriptions: GraphDescriptionFactory) -> Self {
        Self {
            descriptions,
            provider,
        }
    }

    /// Prepare and warm one graph at the negotiated Asterisk link rate.
    ///
    /// The returned object owns its exact-rate graph and bounded conversion
    /// workspaces. Its audiohook operation performs no allocation, locking,
    /// logging, or I/O.
    ///
    /// # Errors
    ///
    /// Returns a typed error for the wrong profile role, invalid rate or frame
    /// bound, graph construction, external-adapter setup, or warm-up failure.
    pub fn prepare(
        &self,
        profile: &ProcessingChain,
        sample_rate_hz: u32,
        maximum_frame_count: u32,
    ) -> Result<PreparedLink, LinkPreparationError> {
        if profile.role != ChainRole::Link {
            return Err(LinkPreparationError::IncorrectRole);
        }
        if !(8_000..=384_000).contains(&sample_rate_hz)
            || !(1..=4096).contains(&maximum_frame_count)
        {
            return Err(LinkError::InvalidConfiguration.into());
        }
        let recipe = self
            .descriptions
            .dynamics_recipe_at_rate(profile, sample_rate_hz)?;
        let description = CString::new(recipe.description)
            .map_err(|_| LinkPreparationError::InvalidDescription)?;
        let mut graph = self.provider.prepare_at_rate_with_plan(
            &description,
            sample_rate_hz,
            maximum_frame_count,
            recipe.buffering,
        )?;
        let maximum = maximum_frame_count as usize;
        let silence = vec![0.0; maximum];
        let mut output = vec![0.0; maximum];
        graph.warm_up(
            &silence,
            &mut output,
            GRAPH_WARMUP_BLOCKS.max(64_usize.div_ceil(maximum)),
        )?;
        graph.finish_warmup();
        Ok(PreparedLink::new(
            sample_rate_hz,
            maximum,
            Box::new(LinkGraph {
                graph,
                peak_guard: PeakGuard::new(sample_rate_hz),
            }),
        )?)
    }
}

struct LinkGraph {
    graph: PreparedGraph,
    peak_guard: PeakGuard,
}

impl ExactRateGraph for LinkGraph {
    fn process_exact(&mut self, input: &[f32], output: &mut [f32]) -> bool {
        if self.graph.process_block(input, output).is_err() {
            return false;
        }
        self.peak_guard.apply(output);
        true
    }
    fn buffering_state(&self) -> usbradioplus_core::ProgrammeBuffering {
        self.graph.buffering_state()
    }
}

#[cfg(test)]
#[path = "tests/link_tests.rs"]
mod tests;
