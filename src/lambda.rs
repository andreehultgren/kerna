use axum::{Router, body::Body as AxumBody};
use http_body_util::BodyExt;
use lambda_http::{Body as LambdaBody, Error, Request, Response, service_fn};
use tower::ServiceExt;

/// Run an Axum router directly inside AWS Lambda (`provided.al2023`) with zero extra adapters.
pub async fn run_lambda(router: Router) -> Result<(), Error> {
    lambda_http::run(service_fn(move |req: Request| {
        let app = router.clone();
        async move {
            let (parts, body) = req.into_parts();
            let axum_body = match body {
                LambdaBody::Empty => AxumBody::empty(),
                LambdaBody::Text(s) => AxumBody::from(s),
                LambdaBody::Binary(b) => AxumBody::from(b),
                _ => AxumBody::empty(),
            };
            let axum_req = http::Request::from_parts(parts, axum_body);
            let resp = app.oneshot(axum_req).await?;
            let (resp_parts, resp_body) = resp.into_parts();
            let bytes = resp_body.collect().await?.to_bytes();
            let lambda_body = match std::str::from_utf8(&bytes) {
                Ok(s) => LambdaBody::Text(s.to_string()),
                Err(_) => LambdaBody::Binary(bytes.to_vec()),
            };
            Ok::<Response<LambdaBody>, Error>(Response::from_parts(resp_parts, lambda_body))
        }
    }))
    .await
}
