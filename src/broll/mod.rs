pub mod local;
pub mod resolver;
pub mod stock;

pub use local::LocalBrollProvider;
pub use resolver::BrollResolver;
pub use stock::{
    build_stock_search_queries, score_pixabay_hit, PexelsProvider, PixabayProvider, StockCandidate,
};
