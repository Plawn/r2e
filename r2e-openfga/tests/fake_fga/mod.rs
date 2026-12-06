//! An in-memory OpenFGA gRPC server for the plugin boot tests.
//!
//! Implements just the RPCs the `OpenFga` plugin and `GrpcBackend::check`
//! call, over a real tonic HTTP/2 listener on `127.0.0.1:0`, and records
//! what it was asked so tests can assert on the wire requests. `ListStores`
//! pages one store at a time so the plugin's pagination loop is exercised.

use std::collections::HashMap;
use std::convert::Infallible;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use r2e_openfga::model_convert::CompiledModel;
use r2e_openfga::proto::{
    AuthorizationModel, CheckRequest, CheckResponse, CreateStoreRequest, CreateStoreResponse,
    GetStoreRequest, GetStoreResponse, ListStoresRequest, ListStoresResponse,
    ReadAuthorizationModelRequest, ReadAuthorizationModelResponse,
    ReadAuthorizationModelsRequest, ReadAuthorizationModelsResponse, Store,
    WriteAuthorizationModelRequest, WriteAuthorizationModelResponse,
};
use r2e_openfga::tonic::codegen::{http, Body, BoxFuture, Service, StdError};
use r2e_openfga::tonic::{self, Request, Status};

#[derive(Default)]
pub struct FakeState {
    pub stores: Vec<Store>,
    /// Models per store id, newest first.
    pub models: HashMap<String, Vec<AuthorizationModel>>,
    /// Names passed to `CreateStore`.
    pub created: Vec<String>,
    /// Number of `WriteAuthorizationModel` calls.
    pub written_models: usize,
    pub checks: Vec<CheckRequest>,
    next_id: u32,
}

#[derive(Clone, Default)]
pub struct FakeFga {
    pub state: Arc<Mutex<FakeState>>,
}

impl FakeFga {
    /// Bind `127.0.0.1:0`, serve in the background, return the endpoint URL.
    pub async fn start(&self) -> String {
        let incoming = tonic::transport::server::TcpIncoming::bind(
            "127.0.0.1:0".parse().expect("loopback addr"),
        )
        .expect("bind fake OpenFGA");
        let addr = incoming.local_addr().expect("local addr");
        let svc = self.clone();
        r2e_core::rt::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(svc)
                .serve_with_incoming(incoming)
                .await;
        });
        format!("http://{addr}")
    }

    pub fn add_store(&self, id: &str, name: &str) {
        self.state.lock().unwrap().stores.push(Store {
            id: id.to_owned(),
            name: name.to_owned(),
            ..Default::default()
        });
    }

    /// Push `model` as the newest model of `store_id`.
    pub fn add_model(&self, store_id: &str, model_id: &str, model: &CompiledModel) {
        self.state
            .lock()
            .unwrap()
            .models
            .entry(store_id.to_owned())
            .or_default()
            .insert(
                0,
                AuthorizationModel {
                    id: model_id.to_owned(),
                    schema_version: model.schema_version.clone(),
                    type_definitions: model.type_definitions.clone(),
                    conditions: model.conditions.clone(),
                },
            );
    }

    fn fresh_id(st: &mut FakeState, prefix: &str) -> String {
        st.next_id += 1;
        format!("{prefix}{:04}", st.next_id)
    }

    fn handle_list_stores(&self, req: ListStoresRequest) -> Result<ListStoresResponse, Status> {
        let st = self.state.lock().unwrap();
        let start: usize = if req.continuation_token.is_empty() {
            0
        } else {
            req.continuation_token
                .parse()
                .map_err(|_| Status::invalid_argument("bad continuation token"))?
        };
        let end = (start + 1).min(st.stores.len());
        Ok(ListStoresResponse {
            stores: st.stores[start.min(end)..end].to_vec(),
            continuation_token: if end < st.stores.len() {
                end.to_string()
            } else {
                String::new()
            },
        })
    }

    fn handle_get_store(&self, req: GetStoreRequest) -> Result<GetStoreResponse, Status> {
        let st = self.state.lock().unwrap();
        st.stores
            .iter()
            .find(|s| s.id == req.store_id)
            .map(|s| GetStoreResponse {
                id: s.id.clone(),
                name: s.name.clone(),
                ..Default::default()
            })
            .ok_or_else(|| Status::not_found(format!("no store `{}`", req.store_id)))
    }

    fn handle_create_store(&self, req: CreateStoreRequest) -> Result<CreateStoreResponse, Status> {
        let mut st = self.state.lock().unwrap();
        let id = Self::fresh_id(&mut st, "01STORE");
        st.created.push(req.name.clone());
        st.stores.push(Store {
            id: id.clone(),
            name: req.name.clone(),
            ..Default::default()
        });
        Ok(CreateStoreResponse {
            id,
            name: req.name,
            ..Default::default()
        })
    }

    fn handle_read_models(
        &self,
        req: ReadAuthorizationModelsRequest,
    ) -> Result<ReadAuthorizationModelsResponse, Status> {
        let st = self.state.lock().unwrap();
        let models = st
            .models
            .get(&req.store_id)
            .and_then(|m| m.first().cloned())
            .into_iter()
            .collect();
        Ok(ReadAuthorizationModelsResponse {
            authorization_models: models,
            continuation_token: String::new(),
        })
    }

    fn handle_read_model(
        &self,
        req: ReadAuthorizationModelRequest,
    ) -> Result<ReadAuthorizationModelResponse, Status> {
        let st = self.state.lock().unwrap();
        st.models
            .get(&req.store_id)
            .and_then(|m| m.iter().find(|m| m.id == req.id).cloned())
            .map(|m| ReadAuthorizationModelResponse {
                authorization_model: Some(m),
            })
            .ok_or_else(|| Status::not_found(format!("no model `{}`", req.id)))
    }

    fn handle_write_model(
        &self,
        req: WriteAuthorizationModelRequest,
    ) -> Result<WriteAuthorizationModelResponse, Status> {
        let mut st = self.state.lock().unwrap();
        let id = Self::fresh_id(&mut st, "01MODEL");
        st.written_models += 1;
        st.models.entry(req.store_id).or_default().insert(
            0,
            AuthorizationModel {
                id: id.clone(),
                schema_version: req.schema_version,
                type_definitions: req.type_definitions,
                conditions: req.conditions,
            },
        );
        Ok(WriteAuthorizationModelResponse {
            authorization_model_id: id,
        })
    }

    fn handle_check(&self, req: CheckRequest) -> Result<CheckResponse, Status> {
        self.state.lock().unwrap().checks.push(req);
        Ok(CheckResponse {
            allowed: true,
            resolution: String::new(),
        })
    }
}

/// Adapts a synchronous handler to tonic's `UnaryService`.
struct Unary<F, Resp>(F, PhantomData<fn() -> Resp>);

impl<Req, Resp, F> tonic::server::UnaryService<Req> for Unary<F, Resp>
where
    F: FnMut(Req) -> Result<Resp, Status>,
    Resp: Send + 'static,
{
    type Response = Resp;
    type Future = std::future::Ready<Result<tonic::Response<Resp>, Status>>;

    fn call(&mut self, request: Request<Req>) -> Self::Future {
        std::future::ready((self.0)(request.into_inner()).map(tonic::Response::new))
    }
}

async fn unary<B, Req, Resp>(
    req: http::Request<B>,
    handler: impl FnMut(Req) -> Result<Resp, Status>,
) -> http::Response<tonic::body::Body>
where
    B: Body + Send + 'static,
    B::Error: Into<StdError> + Send + 'static,
    Req: prost::Message + Default + Send + 'static,
    Resp: prost::Message + Send + 'static,
{
    let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
    grpc.unary(Unary(handler, PhantomData), req).await
}

impl<B> Service<http::Request<B>> for FakeFga
where
    B: Body + Send + 'static,
    B::Error: Into<StdError> + Send + 'static,
{
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<B>) -> Self::Future {
        let fake = self.clone();
        let method = req.uri().path().rsplit('/').next().unwrap_or("").to_owned();
        Box::pin(async move {
            let resp = match method.as_str() {
                "ListStores" => unary(req, |r| fake.handle_list_stores(r)).await,
                "GetStore" => unary(req, |r| fake.handle_get_store(r)).await,
                "CreateStore" => unary(req, |r| fake.handle_create_store(r)).await,
                "ReadAuthorizationModels" => unary(req, |r| fake.handle_read_models(r)).await,
                "ReadAuthorizationModel" => unary(req, |r| fake.handle_read_model(r)).await,
                "WriteAuthorizationModel" => unary(req, |r| fake.handle_write_model(r)).await,
                "Check" => unary(req, |r| fake.handle_check(r)).await,
                other => Status::unimplemented(format!("fake OpenFGA: {other}")).into_http(),
            };
            Ok(resp)
        })
    }
}

impl tonic::server::NamedService for FakeFga {
    const NAME: &'static str = "openfga.v1.OpenFGAService";
}
