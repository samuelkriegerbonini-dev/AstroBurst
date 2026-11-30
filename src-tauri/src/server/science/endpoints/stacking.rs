use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use ndarray::Array2;
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

use astroburst_lib::core::imaging::calibration_pipeline::validate_cosmetic_config;
use astroburst_lib::core::stacking::combine::{validate_frame_weights, validate_minmax_counts};
use astroburst_lib::core::stacking::memory::{effective_memory, MemoryInfo};
use astroburst_lib::core::stacking::STAGE_LOW_MEMORY;
use astroburst_lib::infra::image_source::load_plane_header;
use astroburst_lib::infra::paths::plain;
use astroburst_lib::infra::progress::ProgressHandle;
use astroburst_lib::service::stacking::{
    drizzle_outcome, output_name, pipeline_steps, run_pipeline_outcome, stack_outcome, DrizzleRequest, PipelineRequest,
    StackRequest, StackingOutcome, StackingProduct, StackingRun,
};
use astroburst_lib::types::header::HduHeader;
use astroburst_lib::types::image_ref::ImageRef;
use astroburst_lib::types::stacking::{CombineMethod, RejectionMethod};

use crate::error::AppError;
use crate::extractors::SessionExtractor;
use crate::handlers::stacking::require_positive;
use crate::science::error::ScienceError;
use crate::science::guard::confine;
use crate::science::jobs::{run_science_job, Finished, Product};
use crate::science::state::ScienceState;
use crate::session::Session;
use crate::state::AppState;

const STACK: &str = "stack";
const DRIZZLE: &str = "drizzle";
const PIPELINE: &str = "pipeline";
const STACKED: &str = "stacked";
const DRIZZLED: &str = "drizzled";

const FIELD_OUTPUT_DIR: &str = "output_dir";
const FIELD_NAME: &str = "name";
const FIELD_FRAMES_COMBINED: &str = "frames_combined";
const FIELD_FRAMES_EXCLUDED: &str = "frames_excluded";
const FIELD_CARDS: &str = "cards";
const DESKTOP_PREVIEW_FIELDS: [&str; 3] = ["png_path", "channel_previews", "rgb_preview"];
const FIELD_MASTERS: &str = "masters";
const FIELD_PNG_PATH: &str = "png_path";

pub(crate) async fn stack(
    SessionExtractor(session): SessionExtractor,
    State(state): State<AppState>,
    Extension(science): Extension<Arc<ScienceState>>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ScienceError> {
    let mut request: StackRequest = request_body(body)?;
    confined(&science, request.paths.clone()).await?;
    require_frames(&request.paths)?;
    let config = request.config().map_err(bad_request)?;
    require_positive("sigma_low", f64::from(config.sigma_low))?;
    require_positive("sigma_high", f64::from(config.sigma_high))?;
    let frames = request.paths.len();
    validate_frame_weights(config.weights.as_deref(), frames).map_err(bad_request)?;
    validate_minmax_counts(config.rejection, config.minmax_low, config.minmax_high, frames).map_err(bad_request)?;
    request.name = Some(product_stem(&session, request.name.as_deref(), STACKED));
    let total = request.tick_total();
    start(&state, &session, &science, STACK, total, move |output_dir, memory, progress| {
        stack_job(request, output_dir, memory, progress)
    })
}

pub(crate) async fn drizzle(
    SessionExtractor(session): SessionExtractor,
    State(state): State<AppState>,
    Extension(science): Extension<Arc<ScienceState>>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ScienceError> {
    let mut request: DrizzleRequest = request_body(body)?;
    confined(&science, request.paths.clone()).await?;
    require_frames(&request.paths)?;
    let config = request.config().map_err(bad_request)?;
    require_positive("scale", config.scale)?;
    require_positive("pixfrac", config.pixfrac)?;
    require_positive("sigma_low", f64::from(config.sigma_low))?;
    require_positive("sigma_high", f64::from(config.sigma_high))?;
    request.name = Some(product_stem(&session, request.name.as_deref(), DRIZZLED));
    let total = request.tick_total();
    start(&state, &session, &science, DRIZZLE, total, move |output_dir, memory, progress| {
        drizzle_job(request, output_dir, memory, progress)
    })
}

pub(crate) async fn pipeline(
    SessionExtractor(session): SessionExtractor,
    State(state): State<AppState>,
    Extension(science): Extension<Arc<ScienceState>>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ScienceError> {
    let name = match body.get(FIELD_NAME) {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(name.clone()),
        Some(_) => return Err(AppError::BadRequest("name must be a string".into()).into()),
    };
    let request: PipelineRequest = request_body(body)?;
    confined(&science, pipeline_paths(&request)).await?;
    if request.channels.is_empty() {
        return Err(AppError::BadRequest("channels must not be empty".into()).into());
    }
    for (field, value) in [("sigma_low", request.sigma_low), ("sigma_high", request.sigma_high)] {
        if let Some(value) = value {
            require_positive(field, f64::from(value))?;
        }
    }
    if let Some(name) = request.rejection.as_deref() {
        RejectionMethod::from_name(name).map_err(AppError::BadRequest)?;
    }
    if let Some(name) = request.combine.as_deref() {
        CombineMethod::from_name(name).map_err(AppError::BadRequest)?;
    }
    if let Some(cosmetic) = &request.cosmetic {
        validate_cosmetic_config(cosmetic).map_err(AppError::BadRequest)?;
    }
    let stem = product_stem(&session, name.as_deref(), PIPELINE);
    let total = pipeline_steps(request.channels.len());
    start(&state, &session, &science, PIPELINE, total, move |output_dir, memory, progress| {
        pipeline_job(request, &stem, output_dir, memory, progress)
    })
}

fn stack_job(
    mut request: StackRequest,
    output_dir: &str,
    memory: Option<MemoryInfo>,
    progress: &ProgressHandle,
) -> anyhow::Result<StackingOutcome> {
    request.output_dir = output_dir.to_owned();
    let cancelled = || progress.is_cancelled();
    let on_stage = |stage: &str| report_stage(progress, stage);
    let run = StackingRun { cancelled: &cancelled, on_stage: &on_stage, memory };
    stack_outcome(&request, &run, &skip_preview)
}

fn drizzle_job(
    mut request: DrizzleRequest,
    output_dir: &str,
    memory: Option<MemoryInfo>,
    progress: &ProgressHandle,
) -> anyhow::Result<StackingOutcome> {
    request.output_dir = output_dir.to_owned();
    let cancelled = || progress.is_cancelled();
    let on_stage = |stage: &str| report_stage(progress, stage);
    let run = StackingRun { cancelled: &cancelled, on_stage: &on_stage, memory };
    drizzle_outcome(&request, &run, &skip_preview)
}

fn pipeline_job(
    request: PipelineRequest,
    name: &str,
    output_dir: &str,
    memory: Option<MemoryInfo>,
    progress: &ProgressHandle,
) -> anyhow::Result<StackingOutcome> {
    let cancelled = || progress.is_cancelled();
    let on_step = |current: u64, total: u64, stage: &str| progress.report(current, total, stage);
    run_pipeline_outcome(request, output_dir, Some(name), memory, &cancelled, &on_step, &skip_preview)
        .map_err(anyhow::Error::msg)
}

fn start<F>(
    state: &AppState,
    session: &Arc<Session>,
    science: &Arc<ScienceState>,
    action: &'static str,
    total: u64,
    body: F,
) -> Result<(StatusCode, Json<Value>), ScienceError>
where
    F: FnOnce(&str, Option<MemoryInfo>, &ProgressHandle) -> anyhow::Result<StackingOutcome> + Send + 'static,
{
    let output_root = plain(&science.cfg.output_root);
    let job_root = output_root.clone();
    let (status, Json(mut accepted)) =
        run_science_job(state, session, science, action, total, move |job, progress| {
            let output_dir = job_output_dir(&job_root, action, &job.id);
            finished(body(&output_dir.to_string_lossy(), effective_memory(), progress)?)
        })?;
    if let Some(job_id) = accepted["job_id"].as_str().map(str::to_owned) {
        accepted[FIELD_OUTPUT_DIR] = json!(job_output_dir(&output_root, action, &job_id).to_string_lossy());
    }
    Ok((status, Json(accepted)))
}

fn finished(outcome: StackingOutcome) -> anyhow::Result<Finished> {
    let StackingOutcome { mut result, frames_combined, frames_excluded, warnings, products } = outcome;
    let products = products
        .into_iter()
        .map(session_product)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let cards: Map<String, Value> = products
        .iter()
        .map(|product| (product.name.clone(), cards_json(&product.header)))
        .collect();
    result[FIELD_FRAMES_COMBINED] = json!(frames_combined);
    result[FIELD_FRAMES_EXCLUDED] = json!(frames_excluded);
    result[FIELD_CARDS] = Value::Object(cards);
    without_desktop_previews(&mut result);
    Ok(Finished { result, warnings, products })
}

fn session_product(product: StackingProduct) -> anyhow::Result<Product> {
    let header = match product.fits_path.as_deref() {
        Some(path) => load_plane_header(&ImageRef::parse(path))?,
        None => HduHeader::empty(),
    };
    Ok(Product { name: product.name, image: product.image, header })
}

fn cards_json(header: &HduHeader) -> Value {
    header
        .cards
        .iter()
        .map(|(key, value)| json!({ "key": key, "value": value }))
        .collect()
}

fn without_desktop_previews(result: &mut Value) {
    for field in DESKTOP_PREVIEW_FIELDS {
        if let Some(preview) = result.get_mut(field) {
            *preview = Value::Null;
        }
    }
    if let Some(masters) = result.get_mut(FIELD_MASTERS).and_then(Value::as_array_mut) {
        for master in masters {
            if let Some(preview) = master.get_mut(FIELD_PNG_PATH) {
                *preview = Value::Null;
            }
        }
    }
}

fn skip_preview(_: &Array2<f32>, _: &str) -> anyhow::Result<()> {
    Ok(())
}

fn report_stage(progress: &ProgressHandle, stage: &str) {
    if stage == STAGE_LOW_MEMORY {
        progress.emit_stage(stage);
    } else {
        progress.tick_with_stage(stage);
    }
}

fn request_body<T: DeserializeOwned>(body: Value) -> Result<T, ScienceError> {
    if body.get(FIELD_OUTPUT_DIR).is_some() {
        return Err(AppError::BadRequest(
            "output_dir is chosen by the server: each job writes its products to its own folder under ASTROBURST_OUTPUT_ROOT, named output_dir in the 202 answer".into(),
        )
        .into());
    }
    serde_json::from_value(body).map_err(|e| AppError::BadRequest(format!("invalid request body: {e}")).into())
}

async fn confined(science: &ScienceState, paths: Vec<String>) -> Result<(), ScienceError> {
    if science.cfg.guarded() {
        confine(&science.cfg, paths).await
    } else {
        Ok(())
    }
}

fn require_frames(paths: &[String]) -> Result<(), ScienceError> {
    if paths.is_empty() {
        return Err(AppError::BadRequest("paths must not be empty".into()).into());
    }
    Ok(())
}

fn bad_request(error: anyhow::Error) -> ScienceError {
    AppError::BadRequest(format!("{error:#}")).into()
}

fn pipeline_paths(request: &PipelineRequest) -> Vec<String> {
    let calibration = [&request.bias_paths, &request.dark_paths, &request.flat_paths, &request.flat_dark_paths];
    request
        .channels
        .iter()
        .flat_map(|channel| &channel.paths)
        .chain(calibration.into_iter().flatten())
        .cloned()
        .collect()
}

fn product_stem(session: &Session, name: Option<&str>, default: &str) -> String {
    match name {
        Some(name) => output_name(Some(name), default),
        None => session.next_free_ref(default),
    }
}

fn job_output_dir(root: &Path, action: &str, job_id: &str) -> PathBuf {
    root.join(format!("{action}-{job_id}"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{header, Method, Request, StatusCode};
    use axum::Router;
    use ndarray::Array2;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use astroburst_lib::core::stacking::memory::{effective_memory, MemoryInfo};
    use astroburst_lib::infra::fits::reader::load_fits_image;
    use astroburst_lib::infra::fits::writer::write_fits_mono;
    use astroburst_lib::infra::image_source::load_plane_header;
    use astroburst_lib::infra::progress::{ProgressHandle, ProgressPayload};
    use astroburst_lib::service::stacking::{self as service, DrizzleRequest, PipelineRequest, StackRequest, StackingRun};
    use astroburst_lib::types::header::HduHeader;
    use astroburst_lib::types::image_ref::ImageRef;

    use super::{drizzle_job, pipeline_job, stack_job};
    use crate::config::ServerConfig;
    use crate::job::JobStatus;
    use crate::router::build_router_with;
    use crate::science::config::ScienceConfig;
    use crate::science::state::ScienceState;
    use crate::session::Session;
    use crate::state::AppState;

    const TOKEN: &str = "stacking-token-0123456789";
    const XTRANS_LAYOUT: &str = "GBGGRGRGRBGBGBGGRGGRGGBGBGBRGRGRGGBG";
    const TINY_MEMORY: MemoryInfo = MemoryInfo { physical_available: 1024, commit_available: 1024 };

    struct Server {
        state: AppState,
        app: Router,
        session: Arc<Session>,
        token: Option<&'static str>,
        _output_root: tempfile::TempDir,
    }

    fn server_with(bind: &str, data_root: Option<&Path>) -> Server {
        let output_root = tempfile::tempdir().unwrap();
        let mut vars = vec![("ASTROBURST_OUTPUT_ROOT".to_owned(), output_root.path().to_str().unwrap().to_owned())];
        if let Some(root) = data_root {
            vars.push(("ASTROBURST_SERVER_ROOT".to_owned(), root.to_str().unwrap().to_owned()));
            vars.push(("ASTROBURST_TOKEN".to_owned(), TOKEN.to_owned()));
        }
        let cfg = ScienceConfig::from_lookup(bind.parse().unwrap(), move |name| {
            vars.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
        });
        let state = AppState::new(Arc::new(ServerConfig::default()));
        let session = state.create_session().unwrap();
        let app = build_router_with(state.clone(), Arc::new(ScienceState::new(cfg)));
        Server { state, app, session, token: data_root.map(|_| TOKEN), _output_root: output_root }
    }

    fn server() -> Server {
        server_with("127.0.0.1:8080", None)
    }

    async fn send(server: &Server, method: Method, uri: &str, body: Body) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = server.token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = server.app.clone().oneshot(request.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn submit(server: &Server, route: &str, body: &Value) -> (StatusCode, Value) {
        let uri = format!("/v2/sessions/{}/{route}/jobs", server.session.id);
        send(server, Method::POST, &uri, Body::from(body.to_string())).await
    }

    async fn run_to_the_end(server: &Server, route: &str, body: &Value) -> (JobStatus, Value, Value) {
        let (status, accepted) = submit(server, route, body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "POST /v2/sessions/:sid/{route}/jobs answered {accepted}");
        let job_id = accepted["job_id"].as_str().expect("a job id").to_owned();
        let job = server
            .session
            .jobs
            .get(&job_id)
            .map(|entry| Arc::clone(entry.value()))
            .expect("the job is registered in its session");
        let every_permit = server.state.job_semaphore.acquire_many(server.state.config.jobs_max as u32);
        drop(
            tokio::time::timeout(Duration::from_secs(120), every_permit)
                .await
                .expect("every job worker exits")
                .expect("the job pool is open"),
        );
        let uri = format!("/v2/sessions/{}/jobs/{job_id}/outcome", server.session.id);
        let (status, answer) = send(server, Method::GET, &uri, Body::empty()).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        (job.current_status(), accepted, answer["outcome"].clone())
    }

    fn write_frame(dir: &Path, name: &str, image: &Array2<f32>, cards: &[(&str, &str)]) -> String {
        let mut header = HduHeader::empty();
        for (key, value) in cards {
            header.set(key, (*value).to_owned());
        }
        let path = dir.join(name).to_str().unwrap().to_owned();
        write_fits_mono(&path, image, Some(&header)).unwrap();
        path
    }

    fn star_field(index: usize) -> Array2<f32> {
        Array2::from_shape_fn((96, 96), |(y, x)| {
            let d2 = (y as f32 - 40.0).powi(2) + (x as f32 - 52.0).powi(2);
            100.0 + ((x * 7 + y * 3 + index) % 5) as f32 + 1000.0 * (-d2 / 18.0).exp()
        })
    }

    fn blob(cy: f32, cx: f32) -> Array2<f32> {
        Array2::from_shape_fn((300, 300), |(y, x)| {
            let d2 = (y as f32 - cy).powi(2) + (x as f32 - cx).powi(2);
            100.0 + 1000.0 * (-d2 / 18.0).exp()
        })
    }

    fn star_fields(dir: &Path, count: usize) -> Vec<String> {
        (0..count)
            .map(|i| write_frame(dir, &format!("light{i}.fits"), &star_field(i), &[]))
            .collect()
    }

    fn exposure_frames(dir: &Path, prefix: &str, count: usize, level: f32, exposure: &str) -> Vec<String> {
        (0..count)
            .map(|i| {
                let frame = Array2::from_shape_fn((12, 12), |(y, x)| level + ((x * 7 + y * 3 + i) % 5) as f32);
                write_frame(dir, &format!("{prefix}{i}.fits"), &frame, &[("EXPTIME", exposure)])
            })
            .collect()
    }

    fn never_cancelled() -> bool {
        false
    }

    fn ignore_stage(_: &str) {}

    fn ignore_step(_: u64, _: u64, _: &str) {}

    fn no_preview(_: &Array2<f32>, _: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn desktop_run(memory: Option<MemoryInfo>) -> StackingRun<'static> {
        StackingRun { cancelled: &never_cancelled, on_stage: &ignore_stage, memory }
    }

    fn desktop_pipeline(body: &Value, output_dir: &str, name: &str, memory: Option<MemoryInfo>) -> Result<Value, String> {
        let request: PipelineRequest = serde_json::from_value(body.clone()).unwrap();
        service::run_pipeline_request_cancellable(request, output_dir, Some(name), memory, &never_cancelled, &ignore_step, &no_preview)
    }

    fn quiet_progress() -> ProgressHandle {
        ProgressHandle::with_sink(Arc::new(|_: &ProgressPayload| {}), 1)
    }

    fn out_dir(dir: &tempfile::TempDir, name: &str) -> String {
        dir.path().join(name).to_str().unwrap().to_owned()
    }

    fn bits(image: &Array2<f32>) -> Vec<u32> {
        image.iter().map(|v| v.to_bits()).collect()
    }

    fn texts(list: &Value) -> Vec<&str> {
        list.as_array().map(|items| items.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
    }

    fn assert_same_product(server: &Server, product: &str, desktop_fits: &str, route_fits: &str, route_cards: &Value) {
        let desktop_image = load_fits_image(desktop_fits).unwrap();
        assert_eq!(bits(&load_fits_image(route_fits).unwrap()), bits(&desktop_image), "{product}: pixels of the FITS products");
        let desktop_header = load_plane_header(&ImageRef::parse(desktop_fits)).unwrap();
        let route_header = load_plane_header(&ImageRef::parse(route_fits)).unwrap();
        assert_eq!(route_header.cards, desktop_header.cards, "{product}: cards of the FITS products");
        let expected_cards: Vec<Value> = desktop_header
            .cards
            .iter()
            .map(|(key, value)| json!({ "key": key, "value": value }))
            .collect();
        assert_eq!(route_cards, &json!(expected_cards), "{product}: cards of the result");
        let entry = server.session.cache.get(product).expect("the product is an image of the session");
        assert_eq!(bits(entry.arr()), bits(&desktop_image), "{product}: pixels of the session image");
        assert_eq!(entry.header().map(|h| h.cards.clone()), Some(desktop_header.cards), "{product}: cards of the session image");
    }

    fn assert_same_fields(route: &Value, desktop: &Value, fields: &[&str]) {
        for field in fields {
            assert!(desktop.get(*field).is_some(), "the desktop answer has no {field}: {desktop}");
            assert_eq!(route[*field], desktop[*field], "{field}");
        }
    }

    #[tokio::test]
    async fn a_stack_through_the_route_gives_the_product_of_the_desktop_service() {
        let server = server();
        let dir = tempfile::tempdir().unwrap();
        let body = json!({ "paths": star_fields(dir.path(), 3), "name": "m31", "rejection": "sigma_clip", "combine": "mean" });
        let mut request: StackRequest = serde_json::from_value(body.clone()).unwrap();
        request.output_dir = out_dir(&dir, "desktop");
        let desktop = service::stack(&request, &desktop_run(effective_memory()), &no_preview).unwrap();

        let (status, accepted, outcome) = run_to_the_end(&server, "stack", &body).await;
        assert_eq!(status, JobStatus::Done, "{outcome}");
        let result = &outcome["result"];
        let route_fits = result["fits_path"].as_str().expect("a FITS product");
        assert!(Path::new(route_fits).starts_with(accepted["output_dir"].as_str().unwrap()), "{route_fits} {accepted}");
        assert_same_product(&server, "m31", desktop["fits_path"].as_str().unwrap(), route_fits, &result["cards"]["m31"]);
        assert_same_fields(
            result,
            &desktop,
            &[
                "dimensions", "frame_count", "rejected_pixels", "offsets", "rejection", "combine", "normalization",
                "rejection_normalization", "normalization_applied", "alignment", "weights_applied", "warnings",
                "companion_planes", "stats",
            ],
        );
        assert_eq!(desktop["frame_count"], json!(3));
        assert_eq!(result["frames_combined"], json!(3));
        assert_eq!(result["frames_excluded"], json!([]));
        assert_eq!(result["png_path"], Value::Null);
        assert_eq!(outcome["warnings"], desktop["warnings"]);
        assert_eq!(outcome["products"], json!([{ "ref": "m31", "present": true }]));
    }

    #[tokio::test]
    async fn a_drizzle_through_the_route_gives_the_product_of_the_desktop_service() {
        let server = server();
        let dir = tempfile::tempdir().unwrap();
        let body = json!({ "paths": star_fields(dir.path(), 2), "name": "m31_drizzled", "align": false, "scale": 2.0 });
        let mut request: DrizzleRequest = serde_json::from_value(body.clone()).unwrap();
        request.output_dir = out_dir(&dir, "desktop");
        let desktop = service::drizzle_stack(&request, &desktop_run(effective_memory()), &no_preview).unwrap();

        let (status, _, outcome) = run_to_the_end(&server, "drizzle", &body).await;
        assert_eq!(status, JobStatus::Done, "{outcome}");
        let result = &outcome["result"];
        let route_fits = result["fits_path"].as_str().expect("a FITS product");
        assert_same_product(&server, "m31_drizzled", desktop["fits_path"].as_str().unwrap(), route_fits, &result["cards"]["m31_drizzled"]);
        assert_same_fields(
            result,
            &desktop,
            &["dimensions", "frame_count", "rejected_pixels", "scale", "alignment", "warnings", "companion_planes", "stats"],
        );
        assert_eq!(result["frames_combined"], json!(2));
        assert_eq!(result["frames_excluded"], json!([]));
        assert_eq!(result["png_path"], Value::Null);
        assert_eq!(outcome["products"], json!([{ "ref": "m31_drizzled", "present": true }]));
    }

    #[tokio::test]
    async fn a_pipeline_through_the_route_gives_the_masters_of_the_desktop_service() {
        let server = server();
        let dir = tempfile::tempdir().unwrap();
        let body = json!({
            "channels": [{ "label": "L", "paths": star_fields(dir.path(), 3) }],
            "align": false,
            "normalize": false,
            "name": "night",
        });
        let desktop = desktop_pipeline(&body, &out_dir(&dir, "desktop"), "night", effective_memory()).unwrap();

        let (status, _, outcome) = run_to_the_end(&server, "pipeline", &body).await;
        assert_eq!(status, JobStatus::Done, "{outcome}");
        let result = &outcome["result"];
        let route_fits = result["masters"][0]["fits_path"].as_str().expect("a master FITS");
        let desktop_fits = desktop["masters"][0]["fits_path"].as_str().unwrap();
        assert_same_product(&server, "night_L", desktop_fits, route_fits, &result["cards"]["night_L"]);
        assert_same_fields(result, &desktop, &["stats", "warnings", "rgb_dimensions", "rgb_palette"]);
        assert_eq!(result["frames_combined"], json!(3));
        assert_eq!(result["frames_excluded"], json!([]));
        assert_eq!(result["masters"][0]["png_path"], Value::Null);
        assert_eq!(result["channel_previews"], Value::Null);
        assert_eq!(outcome["products"], json!([{ "ref": "night_L", "present": true }]));
    }

    #[tokio::test]
    async fn the_stack_and_pipeline_routes_name_the_frame_they_left_out_and_why() {
        let server = server();
        let dir = tempfile::tempdir().unwrap();
        let reference = blob(150.0, 50.0);
        let paths = vec![
            write_frame(dir.path(), "ref.fits", &reference, &[]),
            write_frame(dir.path(), "same.fits", &reference, &[]),
            write_frame(dir.path(), "moved.fits", &blob(150.0, 250.0), &[]),
        ];

        let stack = json!({
            "paths": paths,
            "name": "left_out",
            "rejection": "none",
            "normalization": "none",
            "rejection_normalization": "none",
        });
        let (status, _, outcome) = run_to_the_end(&server, "stack", &stack).await;
        assert_eq!(status, JobStatus::Done, "{outcome}");
        let result = &outcome["result"];
        assert_eq!(result["frames_combined"], json!(2), "{result}");
        let excluded = result["frames_excluded"].as_array().expect("a list of frames left out");
        assert_eq!(excluded.len(), 1, "{result}");
        assert_eq!(excluded[0]["path"], json!(paths[2]));
        assert!(excluded[0].get("channel").is_none(), "{excluded:?}");
        let reason = excluded[0]["reason"].as_str().unwrap();
        let warnings = texts(&outcome["warnings"]);
        assert!(
            warnings.iter().any(|w| w.starts_with("Frame 3 of 3 was left out of the stack: ") && w.ends_with(&format!("it {reason}"))),
            "reason {reason:?} is not the one the engine gives: {warnings:?}"
        );
        let cards = result["cards"]["left_out"].as_array().unwrap();
        assert!(cards.contains(&json!({ "key": "NCOMBINE", "value": "2" })), "{cards:?}");

        let pipeline = json!({
            "channels": [{ "label": "L", "paths": paths }],
            "normalize": false,
            "rejection": "none",
            "name": "left_out_pipeline",
        });
        let (status, _, outcome) = run_to_the_end(&server, "pipeline", &pipeline).await;
        assert_eq!(status, JobStatus::Done, "{outcome}");
        let result = &outcome["result"];
        assert_eq!(result["frames_combined"], json!(2), "{result}");
        assert_eq!(
            result["frames_excluded"],
            json!([{ "path": paths[2], "reason": "could not be aligned to frame 1 (identity, confidence 0.00)", "channel": "L" }])
        );
        assert!(
            texts(&outcome["warnings"]).contains(
                &"Channel 'L': frame 3 of 3 was left out of the stack: it could not be aligned to frame 1 (identity, confidence 0.00)"
            ),
            "{}",
            outcome["warnings"]
        );
    }

    #[tokio::test]
    async fn the_pipeline_route_refuses_x_trans_lights_for_cosmetic_correction_naming_the_file() {
        let server = server();
        let dir = tempfile::tempdir().unwrap();
        let frame = Array2::from_elem((12, 12), 500.0f32);
        let plain = write_frame(dir.path(), "plain0.fits", &frame, &[]);
        let bayer = format!("'{XTRANS_LAYOUT}'");
        let xtrans = write_frame(dir.path(), "xtrans_light.fits", &frame, &[("BAYERPAT", bayer.as_str())]);
        let body = json!({
            "channels": [{ "label": "L", "paths": [plain, xtrans] }],
            "align": false,
            "normalize": false,
            "rejection": "none",
            "cosmetic": {
                "use_master_dark": false,
                "auto_hot_sigma": null,
                "auto_cold_sigma": null,
                "defects": [{ "kind": "point", "x": 4, "y": 4 }],
            },
        });
        let (status, _, outcome) = run_to_the_end(&server, "pipeline", &body).await;
        assert_eq!(status, JobStatus::Error, "{outcome}");
        let error = outcome["error"].as_str().expect("the refusal");
        for needle in ["xtrans_light.fits", "X-Trans"] {
            assert!(error.contains(needle), "missing {needle:?} in {error}");
        }
        assert!(!error.contains("plain0.fits"), "{error}");
        assert_eq!(outcome["products"], json!([]));
    }

    #[tokio::test]
    async fn the_pipeline_route_scales_a_long_dark_down_to_short_lights_and_warns_at_the_ceiling() {
        let server = server();
        let dir = tempfile::tempdir().unwrap();
        let body = |name: &str, light: &str, dark: &str| {
            json!({
                "channels": [{ "label": "L", "paths": exposure_frames(dir.path(), &format!("{name}_light"), 2, 500.0, light) }],
                "dark_paths": exposure_frames(dir.path(), &format!("{name}_dark"), 2, 30.0, dark),
                "bias_paths": exposure_frames(dir.path(), &format!("{name}_bias"), 2, 10.0, "0"),
                "normalize": false,
                "align": false,
                "rejection": "none",
                "name": name,
            })
        };

        let (status, _, short) = run_to_the_end(&server, "pipeline", &body("short", "10", "300")).await;
        assert_eq!(status, JobStatus::Done, "{short}");
        let scales = short["result"]["stats"]["channels"][0]["dark_scales"].as_array().cloned().unwrap_or_default();
        assert_eq!(scales.len(), 2, "{short}");
        for scale in scales {
            let scale = scale.as_f64().unwrap();
            assert!(
                (scale - 10.0 / 300.0).abs() < 1e-6,
                "dark scale {scale} for 10 s lights and 300 s darks, the exposure ratio is {}",
                10.0 / 300.0
            );
        }

        let (status, _, long) = run_to_the_end(&server, "pipeline", &body("long", "1800", "60")).await;
        assert_eq!(status, JobStatus::Done, "{long}");
        assert_eq!(long["result"]["stats"]["channels"][0]["dark_scale_max"].as_f64(), Some(20.0));
        let warnings = texts(&long["warnings"]);
        assert!(
            warnings.iter().any(|w| w.starts_with("Channel 'L': ")
                && w.contains("exposure ratio 30, which is limited to 20")
                && w.contains("about 33.33% of the dark signal")),
            "{warnings:?}"
        );
    }

    #[test]
    fn the_route_jobs_refuse_over_the_memory_budget_with_the_message_of_the_desktop_service() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<String> = (0..2)
            .map(|i| write_frame(dir.path(), &format!("frame{i}.fits"), &Array2::from_elem((48, 40), 100.0 + i as f32), &[]))
            .collect();
        let progress = quiet_progress();

        let stack: StackRequest = serde_json::from_value(json!({ "paths": paths, "align": false })).unwrap();
        let route = stack_job(stack.clone(), &out_dir(&dir, "route_stack"), Some(TINY_MEMORY), &progress)
            .err()
            .expect("the stack ran over its memory budget");
        let desktop = service::stack(
            &StackRequest { output_dir: out_dir(&dir, "desktop_stack"), ..stack },
            &desktop_run(Some(TINY_MEMORY)),
            &no_preview,
        )
        .err()
        .expect("the desktop stack ran over its memory budget");
        assert_eq!(format!("{route:#}"), format!("{desktop:#}"));
        assert!(format!("{route:#}").starts_with("Stacking these 2 frames of 40x48 needs about"), "{route:#}");

        let drizzle: DrizzleRequest = serde_json::from_value(json!({ "paths": paths, "align": false })).unwrap();
        let route = drizzle_job(drizzle.clone(), &out_dir(&dir, "route_drizzle"), Some(TINY_MEMORY), &progress)
            .err()
            .expect("the drizzle ran over its memory budget");
        let desktop = service::drizzle_stack(
            &DrizzleRequest { output_dir: out_dir(&dir, "desktop_drizzle"), ..drizzle },
            &desktop_run(Some(TINY_MEMORY)),
            &no_preview,
        )
        .err()
        .expect("the desktop drizzle ran over its memory budget");
        assert_eq!(format!("{route:#}"), format!("{desktop:#}"));
        assert!(format!("{route:#}").starts_with("Drizzling these 2 frames of 40x48 needs about"), "{route:#}");

        let pipeline = json!({ "channels": [{ "label": "Ha", "paths": paths }], "align": false });
        let request: PipelineRequest = serde_json::from_value(pipeline.clone()).unwrap();
        let route = pipeline_job(request, "night", &out_dir(&dir, "route_pipeline"), Some(TINY_MEMORY), &progress)
            .err()
            .expect("the pipeline ran over its memory budget");
        let desktop = desktop_pipeline(&pipeline, &out_dir(&dir, "desktop_pipeline"), "night", Some(TINY_MEMORY))
            .expect_err("the desktop pipeline ran over its memory budget");
        assert_eq!(format!("{route:#}"), desktop);
        assert!(desktop.starts_with("Channel 'Ha' of the Pipeline needs about"), "{desktop}");
    }

    #[tokio::test]
    async fn the_routes_refuse_a_bad_request_before_a_job_is_queued() {
        let server = server();
        let dir = tempfile::tempdir().unwrap();
        let paths = star_fields(dir.path(), 2);
        let refusals = [
            ("stack", json!({ "paths": paths, "align_method": "zncc" }), "unknown align method 'zncc' (supported: phase_correlation, affine)"),
            ("stack", json!({ "paths": [] }), "paths must not be empty"),
            ("stack", json!({ "paths": paths, "sigma_low": 0.0 }), "sigma_low must be a finite number greater than 0, got 0"),
            ("stack", json!({ "paths": paths, "output_dir": "C:/elsewhere" }), "output_dir is chosen by the server"),
            ("drizzle", json!({ "paths": paths, "kernel": "turbo" }), "unknown kernel 'turbo'"),
            ("drizzle", json!({ "paths": paths, "scale": 0.0 }), "scale must be a finite number greater than 0, got 0"),
            ("pipeline", json!({ "channels": [] }), "channels must not be empty"),
            ("pipeline", json!({ "channels": [{ "label": "L", "paths": paths }], "combine": "average_of_two" }), "average_of_two"),
        ];
        for (route, body, needle) in refusals {
            let (status, answer) = submit(&server, route, &body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route} {body}: {answer}");
            assert_eq!(answer["error"]["code"], "bad_request", "{route} {body}: {answer}");
            let message = answer["error"]["message"].as_str().unwrap_or_default();
            assert!(message.contains(needle), "{route} {body}: {answer}");
        }
        assert!(server.session.jobs.is_empty(), "a refused request queued a job");
    }

    #[tokio::test]
    async fn a_guarded_server_refuses_a_frame_outside_its_roots_on_every_stacking_route() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let server = server_with("0.0.0.0:8080", Some(root.path()));
        let inside = star_fields(root.path(), 1).remove(0);
        let stranger = star_fields(outside.path(), 1).remove(0);
        let bodies = [
            ("stack", json!({ "paths": [inside, stranger] })),
            ("drizzle", json!({ "paths": [inside, stranger] })),
            ("pipeline", json!({ "channels": [{ "label": "L", "paths": [inside] }], "dark_paths": [stranger] })),
        ];
        for (route, body) in bodies {
            let (status, answer) = submit(&server, route, &body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {answer}");
            assert_eq!(answer["error"]["code"], "path_outside_root", "{route}: {answer}");
            let message = answer["error"]["message"].as_str().unwrap_or_default();
            assert!(message.contains(&stranger), "{route}: {answer}");
        }
        assert!(server.session.jobs.is_empty(), "a refused request queued a job");
    }
}
