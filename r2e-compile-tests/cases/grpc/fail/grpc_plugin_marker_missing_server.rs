//! A plugin that adds a raw tonic service declares `Deps = (GrpcMarker,)`.
//! The marker is the provision of the `GrpcServer` plugin and is sealed, so
//! an application that installs such a plugin without `GrpcServer` does not
//! compile: the standard missing-dependency diagnostic names `GrpcMarker`.

use r2e::prelude::*;
use r2e::r2e_grpc::GrpcMarker;
use r2e::{Plugin, PluginBuildContext, PluginBuildError};

/// Brings its own tonic services to the host's gRPC server.
pub struct Connectors;

impl Plugin for Connectors {
    type Provided = ();
    type Deps = (GrpcMarker,);
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        (grpc,): Self::Deps,
        _config: Option<Self::Config>,
        _ctx: &mut PluginBuildContext,
    ) -> Result<Self::Provided, PluginBuildError> {
        grpc.add_service("connector.ConnectorService", None, |routes| routes)?;
        Ok(())
    }
}

fn main() {
    let _ = async {
        AppBuilder::new()
            // No `.plugin(GrpcServer::…)`: nothing provides `GrpcMarker`.
            .plugin(Connectors)
            .build_state()
            .await
    };
}
