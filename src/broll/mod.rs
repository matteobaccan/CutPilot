// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

pub mod local;
pub mod resolver;
pub mod stock;

pub use local::LocalBrollProvider;
pub use resolver::{adaptive_target_clips_for_cue, BrollResolver, ClipPacing};
pub use stock::{
    build_stock_search_queries, score_pixabay_hit, PexelsProvider, PixabayProvider, StockCandidate,
};
