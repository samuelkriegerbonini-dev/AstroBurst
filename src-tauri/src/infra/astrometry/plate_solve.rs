pub use crate::core::astrometry::plate_solve::{
    FieldAnnotation, NovaJob, NovaPending, NovaStage, SolveConfig, SolveResult,
};

#[cfg(feature = "astrometry-net")]
pub use self::astrometry_net_impl::solve_astrometry_net;

#[cfg(feature = "astrometry-net")]
mod astrometry_net_impl {
    use anyhow::{bail, Context, Result};
    use super::{FieldAnnotation, NovaJob, NovaPending, NovaStage, SolveConfig, SolveResult};
    use crate::core::astrometry::plate_solve::{parity_name, SOLVER_ASTROMETRY_NET};
    use crate::infra::net::http::{get_with_retry, HttpProfile};
    use crate::types::error::AppError;

    const REFERER: &str = "https://nova.astrometry.net/api/login";
    const ERROR_SNIPPET_CHARS: usize = 200;
    const SESSION_LOG_CHARS: usize = 8;
    const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
    const POLLS_PER_LOG: u64 = 10;
    const POOL_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);
    const CANCEL_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
    const POLL_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
    const UPLOAD_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
    const JOB_ENDED_WITHOUT_VERDICT: &str = "?";

    async fn poll_json(
        client: &reqwest::Client,
        url: &str,
        label: &str,
        subject: &str,
        reached: NovaJob,
    ) -> Result<serde_json::Value> {
        let pending = |reason: String| anyhow::Error::new(NovaPending { job: reached, reason });
        let (status, body) = get_with_retry(client, url, label, subject, None)
            .await
            .map_err(|error| pending(format!("{error:#}")))?;
        let body = String::from_utf8_lossy(&body);
        let failure = format!("{}: HTTP {} -- {}", label, status, char_prefix(&body, ERROR_SNIPPET_CHARS));
        if status.is_client_error() {
            bail!("{failure}");
        }
        if !status.is_success() {
            return Err(pending(failure));
        }
        parse_json_body(&body, label).map_err(|error| pending(format!("{error:#}")))
    }

    fn client_with_timeout(api_url: &str, timeout: std::time::Duration) -> Result<reqwest::Client> {
        let home = api_host(api_url);
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            if redirect_allowed(home.as_deref(), attempt.url(), attempt.previous().len()) {
                attempt.follow()
            } else {
                attempt.error("redirect refused: astrometry.net requests only follow https redirects on the configured server")
            }
        });
        Ok(reqwest::Client::builder()
            .user_agent(HttpProfile::request().user_agent)
            .timeout(timeout)
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .redirect(policy)
            .build()?)
    }

    pub(super) fn api_host(api_url: &str) -> Option<String> {
        reqwest::Url::parse(api_url.trim()).ok()?.host_str().map(str::to_ascii_lowercase)
    }

    pub(super) fn redirect_allowed(home: Option<&str>, target: &reqwest::Url, hops: usize) -> bool {
        let rule = HttpProfile::request().redirect;
        hops <= rule.max_hops
            && (!rule.https_only || target.scheme() == "https")
            && matches!((home, target.host_str()), (Some(home), Some(host)) if home.eq_ignore_ascii_case(host))
    }

    pub(super) fn char_prefix(text: &str, max_chars: usize) -> &str {
        text.char_indices().nth(max_chars).map_or(text, |(end, _)| &text[..end])
    }

    pub(super) fn parse_annotations(json: &serde_json::Value) -> Vec<FieldAnnotation> {
        let mut result = Vec::new();
        let annotations = match json["annotations"].as_array() {
            Some(a) => a,
            None => return result,
        };
        for ann in annotations {
            let kind = ann["type"].as_str().unwrap_or("").to_string();
            let names: Vec<String> = ann["names"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::trim).filter(|name| !name.is_empty()).map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let pixelx = ann["pixelx"].as_f64().unwrap_or(0.0);
            let pixely = ann["pixely"].as_f64().unwrap_or(0.0);
            let radius = ann["radius"].as_f64();
            if !kind.is_empty() {
                result.push(FieldAnnotation {
                    kind,
                    names,
                    pixelx,
                    pixely,
                    radius,
                });
            }
        }
        result
    }

    pub(super) fn parse_json_body(body: &str, label: &str) -> Result<serde_json::Value> {
        serde_json::from_str(body).with_context(|| {
            format!("{}: invalid JSON -- {}", label, char_prefix(body, ERROR_SNIPPET_CHARS))
        })
    }

    async fn parse_json_response(resp: reqwest::Response, label: &str) -> Result<serde_json::Value> {
        let status = resp.status();
        let body = resp.text().await
            .with_context(|| format!("{}: failed to read response body", label))?;
        if !status.is_success() {
            bail!("{}: HTTP {} -- {}", label, status, body);
        }
        parse_json_body(&body, label)
    }

    pub(super) fn first_job_id(submission: &serde_json::Value) -> Option<u64> {
        submission["jobs"].as_array()?.iter().filter_map(|j| j.as_u64()).find(|&id| id > 0)
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub(super) struct Calibration {
        pub ra: f64,
        pub dec: f64,
        pub orientation: Option<f64>,
        pub parity: Option<f64>,
        pub pixscale: f64,
    }

    pub(super) fn parse_calibration(cal: &serde_json::Value, jid: u64) -> Result<Calibration> {
        let finite = |key: &str| cal[key].as_f64().filter(|v| v.is_finite());
        let unusable = |key: &str| {
            anyhow::anyhow!("astrometry.net calibration for job {jid} has no usable {key}; the solve cannot be used")
        };
        let ra = finite("ra").ok_or_else(|| unusable("ra"))?;
        let dec = finite("dec").ok_or_else(|| unusable("dec"))?;
        let pixscale = finite("pixscale").filter(|v| *v > 0.0).ok_or_else(|| unusable("pixscale"))?;
        Ok(Calibration {
            ra,
            dec,
            orientation: finite("orientation"),
            parity: finite("parity"),
            pixscale,
        })
    }

    pub(super) fn wcs_cards_from_wcs_file(bytes: &[u8]) -> Result<Vec<(String, String)>> {
        let header = crate::infra::fits::reader::parse_header_at(bytes, 0)
            .context("astrometry.net wcs_file is not a FITS header")?
            .header;
        let cards: Vec<(String, String)> = header
            .cards
            .iter()
            .filter(|(key, _)| crate::infra::fits::writer::is_wcs_card(key.trim()))
            .map(|(key, value)| (key.trim().to_string(), value.clone()))
            .collect();
        for key in ["CRVAL1", "CRVAL2", "CRPIX1", "CRPIX2"] {
            if !cards.iter().any(|(k, _)| k == key) {
                bail!("astrometry.net wcs_file has no {key}");
            }
        }
        Ok(cards)
    }

    async fn fetch_wcs_cards(client: &reqwest::Client, base_url: &str, jid: u64) -> Result<Vec<(String, String)>> {
        let url = format!("{}/wcs_file/{}", base_url, jid);
        let (status, bytes) = get_with_retry(client, &url, "wcs_file", &format!("job {jid}"), Some(REFERER)).await?;
        if !status.is_success() {
            bail!("wcs_file: HTTP {}", status);
        }
        wcs_cards_from_wcs_file(&bytes)
    }

    pub async fn solve_astrometry_net(
        fits_path: &str,
        image_width: usize,
        image_height: usize,
        config: &SolveConfig,
        resume: Option<NovaJob>,
        cancelled: &(dyn Fn() -> bool + Send + Sync),
        on_stage: &(dyn Fn(NovaStage) + Send + Sync),
    ) -> Result<SolveResult> {
        let limit = std::time::Duration::from_secs(config.timeout_secs);
        let reached = std::sync::Mutex::new(resume);
        let report = |stage: NovaStage| {
            if let Some(job) = stage.reached() {
                *reached.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(job);
            }
            on_stage(stage);
        };
        let solve = tokio::time::timeout(
            limit,
            solve_before_deadline(fits_path, image_width, image_height, config, resume, &report),
        );
        tokio::select! {
            biased;
            () = wait_for_cancel(cancelled) => {
                Err(anyhow::Error::new(AppError::Cancelled).context("Plate solve cancelled"))
            }
            outcome = solve => match outcome {
                Ok(result) => result,
                Err(_) => Err(timed_out(
                    config.timeout_secs,
                    *reached.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
                )),
            },
        }
    }

    fn timed_out(timeout_secs: u64, reached: Option<NovaJob>) -> anyhow::Error {
        let Some(job) = reached else {
            return anyhow::anyhow!(
                "Plate solve timed out after {timeout_secs} s; raise the plate-solve timeout in Settings"
            );
        };
        let waiting = match job.job {
            Some(id) => format!("astrometry.net is still solving job {id}"),
            None => format!("astrometry.net has not started a job for submission {} yet", job.submission),
        };
        anyhow::Error::new(NovaPending { job, reason: format!("Plate solve timed out after {timeout_secs} s; {waiting}") })
    }

    async fn wait_for_cancel(cancelled: &(dyn Fn() -> bool + Send + Sync)) {
        while !cancelled() {
            tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
        }
    }

    async fn solve_before_deadline(
        fits_path: &str,
        image_width: usize,
        image_height: usize,
        config: &SolveConfig,
        resume: Option<NovaJob>,
        report: &(dyn Fn(NovaStage) + Send + Sync),
    ) -> Result<SolveResult> {
        if config.api_key.is_empty() {
            bail!("No API key configured. Set your astrometry.net key in Settings.");
        }

        let client = client_with_timeout(&config.api_url, POLL_REQUEST_TIMEOUT)?;
        let base_url = &config.api_url;

        let (subid, known_job) = match resume {
            Some(job) => (job.submission, job.job),
            None => {
                report(NovaStage::Uploading);
                (upload_image(&client, fits_path, config).await?, None)
            }
        };
        report(NovaStage::Queued { submission: subid });
        let jid = match known_job {
            Some(id) => id,
            None => wait_for_job(&client, base_url, subid).await?,
        };
        report(NovaStage::Solving { submission: subid, job: jid });
        let reached = NovaJob { submission: subid, job: Some(jid) };
        let job_subject = format!("job {jid}");
        wait_for_verdict(&client, base_url, jid, reached).await?;

        let cal = poll_json(
            &client,
            &format!("{}/api/jobs/{}/calibration", base_url, jid),
            "Calibration",
            &job_subject,
            reached,
        )
        .await?;

        let Calibration { ra: ra_center, dec: dec_center, orientation, parity, pixscale: pixel_scale } =
            parse_calibration(&cal, jid)?;
        let field_w = pixel_scale * image_width as f64 / 60.0;
        let field_h = pixel_scale * image_height as f64 / 60.0;

        log::info!(
            "Solved: RA={:.4} Dec={:.4} scale={:.3}\"/px orient={:?}deg FOV={:.1}'x{:.1}'",
            ra_center, dec_center, pixel_scale, orientation, field_w, field_h
        );

        let annotations_url = format!("{}/api/jobs/{}/annotations", base_url, jid);
        let annotations = match get_with_retry(&client, &annotations_url, "Annotations", &job_subject, Some(REFERER)).await {
            Ok((status, body)) if status.is_success() => {
                match parse_json_body(&String::from_utf8_lossy(&body), "Annotations") {
                    Ok(json) => parse_annotations(&json),
                    Err(e) => {
                        log::warn!("Failed to parse annotations: {:#}", e);
                        Vec::new()
                    }
                }
            }
            Ok((status, _)) => {
                log::warn!("Annotations request for job {}: HTTP {}", jid, status);
                Vec::new()
            }
            Err(e) => {
                log::warn!("Annotations request failed: {:#}", e);
                Vec::new()
            }
        };

        let mut warnings = Vec::new();
        let wcs_cards = fetch_wcs_cards(&client, base_url, jid).await.unwrap_or_else(|e| {
            log::warn!("WCS file for job {} unavailable: {:#}", jid, e);
            warnings.push(format!(
                "astrometry.net solved the image but its WCS file could not be downloaded ({e:#}); the solution cannot be written to the image, solve again to retry"
            ));
            Vec::new()
        });

        Ok(SolveResult {
            ra_center,
            dec_center,
            orientation,
            pixel_scale,
            field_w_arcmin: field_w,
            field_h_arcmin: field_h,
            annotations,
            wcs_cards,
            solver: SOLVER_ASTROMETRY_NET.to_string(),
            parity: parity.map(|p| parity_name(p > 0.0).to_string()),
            warnings,
            ..SolveResult::default()
        })
    }

    async fn upload_image(client: &reqwest::Client, fits_path: &str, config: &SolveConfig) -> Result<u64> {
        let base_url = &config.api_url;
        let login_body = serde_json::json!({ "apikey": config.api_key });
        let login_resp = client
            .post(format!("{}/api/login", base_url))
            .form(&[("request-json", serde_json::to_string(&login_body)?)])
            .send()
            .await
            .context("Login request failed")?;
        let login_json = parse_json_response(login_resp, "Login").await?;

        let status = login_json["status"].as_str().unwrap_or("");
        if status != "success" {
            bail!(
                "Astrometry.net login failed: {}",
                login_json["errormessage"].as_str().unwrap_or("unknown error")
            );
        }

        let session = login_json["session"]
            .as_str()
            .context("No session in login response")?
            .to_string();

        log::info!("Astrometry.net session: {}", char_prefix(&session, SESSION_LOG_CHARS));

        let mut upload_json = serde_json::json!({
            "session": session,
            "allow_commercial_use": "n",
            "allow_modifications": "n",
            "publicly_visible": "n",
        });

        if let (Some(ra), Some(dec)) = (config.ra_hint, config.dec_hint) {
            upload_json["center_ra"] = serde_json::json!(ra);
            upload_json["center_dec"] = serde_json::json!(dec);
            upload_json["radius"] = serde_json::json!(config.radius_hint.unwrap_or(10.0));
        }
        if let (Some(lo), Some(hi)) = (config.scale_low, config.scale_high) {
            upload_json["scale_lower"] = serde_json::json!(lo);
            upload_json["scale_upper"] = serde_json::json!(hi);
            upload_json["scale_type"] = serde_json::json!("ul");
            upload_json["scale_units"] =
                serde_json::json!(config.scale_units.as_deref().unwrap_or("arcsecperpix"));
        }

        let file_bytes = std::fs::read(fits_path)
            .with_context(|| format!("Failed to read FITS file: {}", fits_path))?;

        let file_name = std::path::Path::new(fits_path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "image.fits".into());

        log::info!("Uploading {} ({} bytes) to astrometry.net", file_name, file_bytes.len());

        let file_part = reqwest::multipart::Part::bytes(file_bytes)
            .file_name(file_name)
            .mime_str("application/fits")?;

        let form = reqwest::multipart::Form::new()
            .text("request-json", serde_json::to_string(&upload_json)?)
            .part("file", file_part);

        let upload_resp = client_with_timeout(base_url, UPLOAD_REQUEST_TIMEOUT)?
            .post(format!("{}/api/upload", base_url))
            .multipart(form)
            .send()
            .await
            .context("Upload request failed")?;
        let upload_data = parse_json_response(upload_resp, "Upload").await?;

        let upload_status = upload_data["status"].as_str().unwrap_or("");
        if upload_status != "success" {
            bail!(
                "Astrometry.net upload failed: {}",
                upload_data["errormessage"].as_str().unwrap_or("unknown error")
            );
        }

        let subid = upload_data["subid"]
            .as_u64()
            .context("No subid in upload response")?;

        log::info!("Submission {}, waiting for job...", subid);
        Ok(subid)
    }

    async fn wait_for_job(client: &reqwest::Client, base_url: &str, subid: u64) -> Result<u64> {
        let reached = NovaJob { submission: subid, job: None };
        let subject = format!("submission {subid}");
        let mut polls: u64 = 0;
        loop {
            tokio::time::sleep(POLL_INTERVAL).await;
            polls += 1;
            let sub_status = poll_json(
                client,
                &format!("{}/api/submissions/{}", base_url, subid),
                "Submission status",
                &subject,
                reached,
            )
            .await?;
            if let Some(id) = first_job_id(&sub_status) {
                log::info!("Job {} started, polling for solution...", id);
                return Ok(id);
            }
            if let Some(message) = sub_status["error_message"].as_str().map(str::trim).filter(|m| !m.is_empty()) {
                bail!(
                    "astrometry.net could not process submission {}: {}",
                    subid,
                    char_prefix(message, ERROR_SNIPPET_CHARS)
                );
            }
            if polls % POLLS_PER_LOG == 0 {
                log::info!("Still waiting for job after {}s...", polls * POLL_INTERVAL.as_secs());
            }
        }
    }

    async fn wait_for_verdict(client: &reqwest::Client, base_url: &str, jid: u64, reached: NovaJob) -> Result<()> {
        let subject = format!("job {jid}");
        let mut polls: u64 = 0;
        loop {
            let job_data =
                poll_json(client, &format!("{}/api/jobs/{}", base_url, jid), "Job status", &subject, reached).await?;
            match job_data["status"].as_str().unwrap_or("") {
                "success" => return Ok(()),
                "failure" => bail!("Plate solve failed on astrometry.net (job {})", jid),
                JOB_ENDED_WITHOUT_VERDICT => bail!("Plate solve ended on astrometry.net without a result (job {})", jid),
                _ => {}
            }
            tokio::time::sleep(POLL_INTERVAL).await;
            polls += 1;
            if polls % POLLS_PER_LOG == 0 {
                log::info!("Job {} still solving after {}s...", jid, polls * POLL_INTERVAL.as_secs());
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    const STRING_KEYS: &[&str] = &["CTYPE1", "CTYPE2", "CUNIT1", "CUNIT2", "DATE"];

    pub(crate) fn nova_wcs_cards() -> Vec<(String, String)> {
        [
            ("WCSAXES", "2"),
            ("CTYPE1", "RA---TAN-SIP"),
            ("CTYPE2", "DEC--TAN-SIP"),
            ("EQUINOX", "2000.0"),
            ("LONPOLE", "180.0"),
            ("LATPOLE", "0.0"),
            ("CRVAL1", "83.822"),
            ("CRVAL2", "-5.391"),
            ("CRPIX1", "512.5"),
            ("CRPIX2", "341.5"),
            ("CUNIT1", "deg"),
            ("CUNIT2", "deg"),
            ("CD1_1", "-5.55E-04"),
            ("CD1_2", "1.23E-05"),
            ("CD2_1", "1.21E-05"),
            ("CD2_2", "5.56E-04"),
            ("A_ORDER", "2"),
            ("A_0_2", "-3.0E-08"),
            ("A_1_1", "5.0E-08"),
            ("A_2_0", "1.2E-07"),
            ("B_ORDER", "2"),
            ("B_0_2", "1.1E-07"),
            ("B_1_1", "-4.0E-08"),
            ("B_2_0", "2.0E-08"),
            ("AP_ORDER", "2"),
            ("AP_0_2", "3.0E-08"),
            ("AP_1_1", "-5.0E-08"),
            ("AP_2_0", "-1.2E-07"),
            ("BP_ORDER", "2"),
            ("BP_0_2", "-1.1E-07"),
            ("BP_1_1", "4.0E-08"),
            ("BP_2_0", "-2.0E-08"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn card(key: &str, value: &str) -> String {
        let text = if STRING_KEYS.contains(&key) {
            format!("{:<8}= '{}'", key, value)
        } else {
            format!("{:<8}= {:>20}", key, value)
        };
        format!("{:<80}", text)
    }

    pub(crate) fn nova_wcs_file_from(wcs_cards: &[(String, String)]) -> Vec<u8> {
        let mut text = String::new();
        for (k, v) in [("SIMPLE", "T"), ("BITPIX", "8"), ("NAXIS", "0"), ("EXTEND", "T")] {
            text.push_str(&card(k, v));
        }
        for (k, v) in wcs_cards {
            text.push_str(&card(k, v));
            if k == "CD2_2" {
                text.push_str(&card("IMAGEW", "1024"));
                text.push_str(&card("IMAGEH", "683"));
            }
        }
        text.push_str(&card("DATE", "2026-10-02T12:00:00"));
        text.push_str(&format!("{:<80}", "COMMENT Solved by the offline test fixture"));
        text.push_str(&format!("{:<80}", "HISTORY Created by the Astrometry.net suite."));
        text.push_str(&format!("{:<80}", "END"));
        while text.len() % 2880 != 0 {
            text.push(' ');
        }
        text.into_bytes()
    }

    pub(crate) fn nova_wcs_file() -> Vec<u8> {
        nova_wcs_file_from(&nova_wcs_cards())
    }
}

#[cfg(all(test, feature = "astrometry-net"))]
mod tests {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use serde_json::json;

    use crate::types::error::AppError;

    use super::astrometry_net_impl::{
        api_host, char_prefix, first_job_id, parse_annotations, parse_calibration, parse_json_body, redirect_allowed,
        wcs_cards_from_wcs_file,
    };
    use super::test_support::{nova_wcs_cards, nova_wcs_file, nova_wcs_file_from};
    use super::{solve_astrometry_net, NovaJob, NovaPending, NovaStage, SolveConfig};

    fn ignore_stage(_: NovaStage) {}

    fn pending_of(err: &anyhow::Error) -> NovaJob {
        err.downcast_ref::<NovaPending>().unwrap_or_else(|| panic!("the error is not pending: {err:#}")).job
    }

    const FULL_CALIBRATION: &str =
        r#"{"ra":83.822,"dec":-5.391,"orientation":91.2,"pixscale":2.0,"parity":1.0,"radius":0.4}"#;

    fn solve_config(api_url: String) -> SolveConfig {
        SolveConfig {
            api_url,
            api_key: "key".into(),
            ra_hint: None,
            dec_hint: None,
            radius_hint: None,
            scale_low: None,
            scale_high: None,
            scale_units: None,
            timeout_secs: 30,
        }
    }

    fn never_cancelled() -> bool {
        false
    }

    fn respond(stream: &mut std::net::TcpStream, status: &str, content_type: &str, body: &[u8]) {
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(body);
    }

    const STARTED_SUBMISSION: &str = r#"{"jobs":[42]}"#;
    const SOLVED_JOB: &str = r#"{"status":"success"}"#;

    fn serve_a_solved_job(calibration: &'static str, wcs_file: Option<Vec<u8>>) -> String {
        serve_a_job(STARTED_SUBMISSION, SOLVED_JOB, calibration, wcs_file)
    }

    fn serve_a_job(
        submission: &'static str,
        job: &'static str,
        calibration: &'static str,
        wcs_file: Option<Vec<u8>>,
    ) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let line = read_request_line(&mut stream);
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                let json = "application/json";
                match path.as_str() {
                    "/api/login" => respond(&mut stream, "200 OK", json, br#"{"status":"success","session":"test-session"}"#),
                    "/api/upload" => respond(&mut stream, "200 OK", json, br#"{"status":"success","subid":7}"#),
                    "/api/submissions/7" => respond(&mut stream, "200 OK", json, submission.as_bytes()),
                    "/api/jobs/42" => respond(&mut stream, "200 OK", json, job.as_bytes()),
                    "/api/jobs/42/calibration" => respond(&mut stream, "200 OK", json, calibration.as_bytes()),
                    "/api/jobs/42/annotations" => respond(&mut stream, "200 OK", json, br#"{"annotations":[]}"#),
                    "/wcs_file/42" => match &wcs_file {
                        Some(bytes) => respond(&mut stream, "200 OK", "application/fits", bytes),
                        None => respond(&mut stream, "404 Not Found", "text/plain", b"no wcs file"),
                    },
                    _ => respond(&mut stream, "404 Not Found", "text/plain", b"unknown route"),
                }
            }
        });
        url
    }

    fn upload_fixture(dir: &tempfile::TempDir) -> String {
        let fits = dir.path().join("upload.fits");
        std::fs::write(&fits, vec![b' '; 2880]).unwrap();
        fits.to_str().unwrap().to_string()
    }

    #[test]
    fn calibration_without_ra_dec_or_pixscale_is_refused() {
        let err = parse_calibration(&json!({"dec": -5.391, "pixscale": 2.0}), 42).unwrap_err().to_string();
        assert!(err.contains("job 42") && err.contains("no usable ra;"), "{err}");
        let err = parse_calibration(&json!({"ra": 83.822, "pixscale": 2.0}), 7).unwrap_err().to_string();
        assert!(err.contains("job 7") && err.contains("no usable dec;"), "{err}");
        let err = parse_calibration(&json!({"ra": 83.822, "dec": -5.391, "pixscale": 0}), 42).unwrap_err().to_string();
        assert!(err.contains("no usable pixscale;"), "{err}");
        let err = parse_calibration(&json!({"ra": 83.822, "dec": -5.391}), 42).unwrap_err().to_string();
        assert!(err.contains("no usable pixscale;"), "{err}");

        let cal = parse_calibration(&serde_json::from_str(FULL_CALIBRATION).unwrap(), 42).unwrap();
        assert_eq!((cal.ra, cal.dec, cal.orientation, cal.pixscale), (83.822, -5.391, Some(91.2), 2.0));
    }

    #[test]
    fn parse_calibration_without_orientation_yields_none_and_keeps_the_parity() {
        let no_orientation = parse_calibration(&json!({"ra": 1.0, "dec": 2.0, "pixscale": 3.0}), 1).unwrap();
        assert_eq!(no_orientation.orientation, None, "a missing orientation must not become a measured 0");
        assert_eq!(no_orientation.parity, None);
        let mirrored = parse_calibration(&json!({"ra": 1.0, "dec": 2.0, "pixscale": 3.0, "orientation": 12.5, "parity": -1.0}), 1).unwrap();
        assert_eq!((mirrored.orientation, mirrored.parity), (Some(12.5), Some(-1.0)));
        let full = parse_calibration(&serde_json::from_str(FULL_CALIBRATION).unwrap(), 42).unwrap();
        assert_eq!(full.parity, Some(1.0));
        let junk = parse_calibration(&json!({"ra": 1.0, "dec": 2.0, "pixscale": 3.0, "orientation": "up", "parity": "odd"}), 1).unwrap();
        assert_eq!((junk.orientation, junk.parity), (None, None));
    }

    #[test]
    fn wcs_file_keeps_only_the_wcs_cards() {
        let cards = wcs_cards_from_wcs_file(&nova_wcs_file()).unwrap();
        let value = |key: &str| cards.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!(value("CTYPE1"), Some("RA---TAN-SIP"));
        assert_eq!(value("A_ORDER"), Some("2"));
        assert_eq!(value("AP_2_0"), Some("-1.2E-07"));
        assert_eq!(value("CRPIX1"), Some("512.5"));
        for key in ["IMAGEW", "IMAGEH", "DATE", "COMMENT", "HISTORY", "SIMPLE", "NAXIS", "BITPIX", "EXTEND"] {
            assert_eq!(value(key), None, "{key} leaked into the WCS cards");
        }
        assert_eq!(cards, nova_wcs_cards());

        let without_crval: Vec<(String, String)> =
            nova_wcs_cards().into_iter().filter(|(k, _)| k != "CRVAL2").collect();
        let err = wcs_cards_from_wcs_file(&nova_wcs_file_from(&without_crval)).unwrap_err().to_string();
        assert!(err.contains("has no CRVAL2"), "{err}");
        assert!(wcs_cards_from_wcs_file(b"not a fits header").is_err());
    }

    #[tokio::test]
    async fn a_successful_solve_returns_the_wcs_cards_of_the_job() {
        let api_url = serve_a_solved_job(FULL_CALIBRATION, Some(nova_wcs_file()));
        let dir = tempfile::tempdir().unwrap();
        let result = solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), None, &never_cancelled, &ignore_stage)
            .await
            .unwrap();
        assert_eq!(result.ra_center, 83.822);
        assert_eq!(result.dec_center, -5.391);
        assert_eq!(result.pixel_scale, 2.0);
        assert_eq!(result.orientation, Some(91.2));
        assert_eq!(result.solver, "astrometry.net");
        assert_eq!(result.parity.as_deref(), Some("flipped"));
        assert!((result.field_w_arcmin - 2.0 * 1024.0 / 60.0).abs() < 1e-9);
        assert!(!result.wcs_cards.is_empty(), "the solve carries no WCS cards");
        assert_eq!(result.wcs_cards, nova_wcs_cards());
    }

    #[tokio::test]
    async fn a_missing_wcs_file_keeps_the_solve_with_no_cards() {
        let api_url = serve_a_solved_job(FULL_CALIBRATION, None);
        let dir = tempfile::tempdir().unwrap();
        let result = solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), None, &never_cancelled, &ignore_stage)
            .await
            .unwrap();
        assert_eq!(result.ra_center, 83.822);
        assert!(result.wcs_cards.is_empty(), "{:?}", result.wcs_cards);
    }

    #[tokio::test]
    async fn a_solve_whose_wcs_file_could_not_be_downloaded_says_why_it_cannot_be_written() {
        let api_url = serve_a_solved_job(FULL_CALIBRATION, None);
        let dir = tempfile::tempdir().unwrap();
        let result = solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), None, &never_cancelled, &ignore_stage)
            .await
            .unwrap();
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
        assert!(
            result.warnings[0].starts_with("astrometry.net solved the image but its WCS file could not be downloaded (")
                && result.warnings[0].ends_with("); the solution cannot be written to the image, solve again to retry"),
            "{:?}",
            result.warnings
        );
        let solved = serve_a_solved_job(FULL_CALIBRATION, Some(nova_wcs_file()));
        let complete = solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(solved), None, &never_cancelled, &ignore_stage)
            .await
            .unwrap();
        assert!(complete.warnings.is_empty(), "{:?}", complete.warnings);
    }

    async fn solve_error(api_url: String) -> String {
        let dir = tempfile::tempdir().unwrap();
        let config = SolveConfig { timeout_secs: 8, ..solve_config(api_url) };
        solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &config, None, &never_cancelled, &ignore_stage)
            .await
            .unwrap_err()
            .to_string()
    }

    #[tokio::test]
    async fn a_submission_nova_could_not_process_fails_with_its_message() {
        let api_url = serve_a_job(
            r#"{"jobs":[],"processing_finished":"2026-10-30 12:00:00","error_message":"Failed to load image: not a FITS file"}"#,
            SOLVED_JOB,
            FULL_CALIBRATION,
            None,
        );
        let err = solve_error(api_url).await;
        assert!(err.contains("submission 7") && err.contains("Failed to load image: not a FITS file"), "{err}");
    }

    #[tokio::test]
    async fn a_job_nova_ends_without_a_verdict_fails() {
        let api_url = serve_a_job(STARTED_SUBMISSION, r#"{"status":"?"}"#, FULL_CALIBRATION, None);
        let err = solve_error(api_url).await;
        assert!(err.contains("job 42") && err.contains("without a result"), "{err}");
    }

    #[tokio::test]
    async fn a_calibration_without_ra_fails_the_solve() {
        let api_url =
            serve_a_solved_job(r#"{"dec":-5.391,"orientation":91.2,"pixscale":2.0}"#, Some(nova_wcs_file()));
        let dir = tempfile::tempdir().unwrap();
        let err = solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), None, &never_cancelled, &ignore_stage)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("job 42") && err.contains("no usable ra;"), "{err}");
    }

    fn read_request_line(stream: &mut std::net::TcpStream) -> String {
        let mut data: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&data[..end]).to_string();
                let lower = head.to_ascii_lowercase();
                let body = &data[end + 4..];
                let complete = if lower.contains("transfer-encoding: chunked") {
                    body.ends_with(b"0\r\n\r\n")
                } else {
                    let expected = lower
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    body.len() >= expected
                };
                if complete {
                    return head.lines().next().unwrap_or_default().to_string();
                }
            }
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return String::new(),
                Ok(n) => data.extend_from_slice(&buf[..n]),
            }
        }
    }

    fn serve_a_submission_that_never_starts(seen: Arc<Mutex<Vec<String>>>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let line = read_request_line(&mut stream);
                let body = if line.starts_with("POST /api/login") {
                    r#"{"status":"success","session":"test-session"}"#
                } else if line.starts_with("POST /api/upload") {
                    r#"{"status":"success","subid":7}"#
                } else {
                    r#"{"jobs":[]}"#
                };
                seen.lock().unwrap().push(line);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            }
        });
        url
    }

    #[tokio::test]
    async fn the_configured_timeout_bounds_the_whole_solve() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let api_url = serve_a_submission_that_never_starts(Arc::clone(&seen));
        let dir = tempfile::tempdir().unwrap();
        let fits = dir.path().join("upload.fits");
        std::fs::write(&fits, vec![b' '; 2880]).unwrap();
        let config = SolveConfig {
            api_url,
            api_key: "key".into(),
            ra_hint: None,
            dec_hint: None,
            radius_hint: None,
            scale_low: None,
            scale_high: None,
            scale_units: None,
            timeout_secs: 1,
        };

        let started = std::time::Instant::now();
        let err = solve_astrometry_net(fits.to_str().unwrap(), 10, 10, &config, None, &never_cancelled, &ignore_stage)
            .await
            .unwrap_err()
            .to_string();
        let elapsed = started.elapsed();
        assert!(err.contains("timed out after 1 s"), "{err}");
        assert!(elapsed < std::time::Duration::from_secs(10), "the solve ran for {elapsed:?}");
        let seen = seen.lock().unwrap().clone();
        assert!(seen.iter().any(|l| l.starts_with("POST /api/login")), "{seen:?}");
        assert!(seen.iter().any(|l| l.starts_with("POST /api/upload")), "{seen:?}");
    }

    fn serve_a_server_that_never_answers() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                held.push(stream);
            }
        });
        url
    }

    async fn solve_with_a_cancel(
        api_url: String,
        cancelled: &(dyn Fn() -> bool + Send + Sync),
    ) -> (anyhow::Error, Duration) {
        let dir = tempfile::tempdir().unwrap();
        let config = SolveConfig { timeout_secs: 3, ..solve_config(api_url) };
        let started = Instant::now();
        let outcome = tokio::time::timeout(
            Duration::from_secs(2),
            solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &config, None, cancelled, &ignore_stage),
        )
        .await;
        let elapsed = started.elapsed();
        let result = outcome.unwrap_or_else(|_| panic!("the solve was still pending {elapsed:?} after it started"));
        (result.unwrap_err(), elapsed)
    }

    fn assert_cancelled(err: &anyhow::Error) {
        assert!(matches!(err.downcast_ref::<AppError>(), Some(AppError::Cancelled)), "{err:#}");
        assert_eq!(err.to_string(), "Plate solve cancelled");
    }

    #[tokio::test]
    async fn a_cancel_stops_a_pending_solve() {
        let started = Instant::now();
        let cancelled = move || started.elapsed() >= Duration::from_millis(100);
        let (err, elapsed) = solve_with_a_cancel(serve_a_server_that_never_answers(), &cancelled).await;
        assert_cancelled(&err);
        assert!(elapsed < Duration::from_secs(1), "the cancel took {elapsed:?}");
    }

    #[tokio::test]
    async fn a_cancel_stops_the_wait_for_the_job() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let api_url = serve_a_submission_that_never_starts(Arc::clone(&seen));
        let uploaded = Arc::clone(&seen);
        let cancelled = move || uploaded.lock().unwrap().iter().any(|l| l.starts_with("POST /api/upload"));
        let (err, _) = solve_with_a_cancel(api_url, &cancelled).await;
        assert_cancelled(&err);
    }

    fn serve_a_flaky_solved_job(
        seen: Arc<Mutex<Vec<String>>>,
        dropped_calibrations: usize,
        busy_job_polls: usize,
    ) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut calibrations = 0usize;
            let mut job_polls = 0usize;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let line = read_request_line(&mut stream);
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                seen.lock().unwrap().push(path.clone());
                let json = "application/json";
                match path.as_str() {
                    "/api/login" => respond(&mut stream, "200 OK", json, br#"{"status":"success","session":"test-session"}"#),
                    "/api/upload" => respond(&mut stream, "200 OK", json, br#"{"status":"success","subid":7}"#),
                    "/api/submissions/7" => respond(&mut stream, "200 OK", json, br#"{"jobs":[42]}"#),
                    "/api/jobs/42" => {
                        job_polls += 1;
                        if job_polls <= busy_job_polls {
                            respond(&mut stream, "503 Service Unavailable", "text/html", b"<html>overloaded</html>");
                        } else {
                            respond(&mut stream, "200 OK", json, br#"{"status":"success"}"#);
                        }
                    }
                    "/api/jobs/42/calibration" => {
                        calibrations += 1;
                        if calibrations <= dropped_calibrations {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                        } else {
                            respond(&mut stream, "200 OK", json, FULL_CALIBRATION.as_bytes());
                        }
                    }
                    "/api/jobs/42/annotations" => respond(&mut stream, "200 OK", json, br#"{"annotations":[]}"#),
                    "/wcs_file/42" => respond(&mut stream, "200 OK", "application/fits", &nova_wcs_file()),
                    _ => respond(&mut stream, "404 Not Found", "text/plain", b"unknown route"),
                }
            }
        });
        url
    }

    fn count(seen: &Arc<Mutex<Vec<String>>>, path: &str) -> usize {
        seen.lock().unwrap().iter().filter(|p| p.as_str() == path).count()
    }

    #[tokio::test]
    async fn a_dropped_calibration_connection_is_retried_and_the_solve_succeeds() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let api_url = serve_a_flaky_solved_job(Arc::clone(&seen), 1, 0);
        let dir = tempfile::tempdir().unwrap();
        let result =
            solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), None, &never_cancelled, &ignore_stage).await;
        let result = result.unwrap_or_else(|e| panic!("the solve failed on one dropped connection: {e:#}"));
        assert_eq!(result.ra_center, 83.822);
        assert_eq!(result.wcs_cards, nova_wcs_cards());
        assert_eq!(count(&seen, "/api/jobs/42/calibration"), 2);
    }

    #[tokio::test]
    async fn an_overloaded_job_status_is_polled_again() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let api_url = serve_a_flaky_solved_job(Arc::clone(&seen), 0, 1);
        let dir = tempfile::tempdir().unwrap();
        let result =
            solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), None, &never_cancelled, &ignore_stage).await;
        let result = result.unwrap_or_else(|e| panic!("the solve failed on one HTTP 503: {e:#}"));
        assert_eq!(result.dec_center, -5.391);
        assert_eq!(count(&seen, "/api/jobs/42"), 2);
    }

    #[tokio::test]
    async fn a_calibration_that_never_answers_names_the_cause() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let api_url = serve_a_flaky_solved_job(Arc::clone(&seen), usize::MAX, 0);
        let dir = tempfile::tempdir().unwrap();
        let err = solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), None, &never_cancelled, &ignore_stage)
            .await
            .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.starts_with("Calibration request failed after 3 attempts"), "{text}");
        assert!(text.contains("job 42"), "{text}");
        assert!(text.matches(": ").count() >= 2, "the transport cause is missing: {text}");
        assert_eq!(count(&seen, "/api/jobs/42/calibration"), 3);
        assert_eq!(pending_of(&err), NovaJob { submission: 7, job: Some(42) });
    }

    #[tokio::test]
    async fn a_solve_reports_its_stages_in_order() {
        let api_url = serve_a_solved_job(FULL_CALIBRATION, Some(nova_wcs_file()));
        let dir = tempfile::tempdir().unwrap();
        let stages = Mutex::new(Vec::new());
        let record = |stage: NovaStage| stages.lock().unwrap().push(stage);
        solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), None, &never_cancelled, &record)
            .await
            .unwrap();
        assert_eq!(
            *stages.lock().unwrap(),
            vec![NovaStage::Uploading, NovaStage::Queued { submission: 7 }, NovaStage::Solving { submission: 7, job: 42 }]
        );
    }

    #[tokio::test]
    async fn a_timeout_after_the_upload_keeps_the_submission_to_check_again() {
        let api_url = serve_a_submission_that_never_starts(Arc::new(Mutex::new(Vec::new())));
        let dir = tempfile::tempdir().unwrap();
        let config = SolveConfig { timeout_secs: 1, ..solve_config(api_url) };
        let err = solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &config, None, &never_cancelled, &ignore_stage)
            .await
            .unwrap_err();
        assert_eq!(pending_of(&err), NovaJob { submission: 7, job: None });
        assert!(err.to_string().contains("timed out after 1 s"), "{err:#}");
    }

    #[tokio::test]
    async fn a_resumed_solve_skips_the_login_and_the_upload() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let api_url = serve_a_flaky_solved_job(Arc::clone(&seen), 0, 0);
        let dir = tempfile::tempdir().unwrap();
        let resume = Some(NovaJob { submission: 7, job: Some(42) });
        let result =
            solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), resume, &never_cancelled, &ignore_stage)
                .await
                .unwrap();
        assert_eq!(result.ra_center, 83.822);
        assert_eq!((count(&seen, "/api/login"), count(&seen, "/api/upload")), (0, 0));
    }

    #[tokio::test]
    async fn an_unknown_submission_is_refused_and_not_pending() {
        let api_url = serve_a_solved_job(FULL_CALIBRATION, Some(nova_wcs_file()));
        let dir = tempfile::tempdir().unwrap();
        let resume = Some(NovaJob { submission: 8, job: None });
        let err =
            solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &solve_config(api_url), resume, &never_cancelled, &ignore_stage)
                .await
                .unwrap_err();
        assert!(err.downcast_ref::<NovaPending>().is_none(), "{err:#}");
        assert!(format!("{err:#}").contains("HTTP 404"), "{err:#}");
    }

    fn serve_a_login_redirect(location_of: impl Fn() -> String + Send + 'static, heads: Arc<Mutex<Vec<String>>>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let head = read_request_head(&mut stream);
                heads.lock().unwrap().push(head);
                let _ = write!(
                    stream,
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    location_of()
                );
            }
        });
        url
    }

    fn read_request_head(stream: &mut std::net::TcpStream) -> String {
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut data: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&data[..end]).to_string();
                let expected = head
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                    .unwrap_or(0);
                if data.len() >= end + 4 + expected {
                    return String::from_utf8_lossy(&data).to_string();
                }
            }
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return String::from_utf8_lossy(&data).to_string(),
                Ok(n) => data.extend_from_slice(&buf[..n]),
            }
        }
    }

    fn serve_another_host(received: Arc<Mutex<Vec<String>>>) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                stream.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                received.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).to_string());
                respond(&mut stream, "500 Internal Server Error", "text/plain", b"other host");
            }
        });
        port
    }

    async fn solve_through_a_login_redirect(scheme: &'static str) -> (String, Vec<String>, Vec<String>) {
        let received = Arc::new(Mutex::new(Vec::new()));
        let port = serve_another_host(Arc::clone(&received));
        let heads = Arc::new(Mutex::new(Vec::new()));
        let api_url = serve_a_login_redirect(move || format!("{scheme}://localhost:{port}/api/login"), Arc::clone(&heads));
        let dir = tempfile::tempdir().unwrap();
        let config = SolveConfig { api_key: "secret-nova-key".into(), timeout_secs: 20, ..solve_config(api_url) };
        let err = solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &config, None, &never_cancelled, &ignore_stage)
            .await
            .unwrap_err();
        let received = received.lock().unwrap().clone();
        let heads = heads.lock().unwrap().clone();
        (format!("{err:#}"), received, heads)
    }

    #[tokio::test]
    async fn a_login_redirected_to_another_host_over_http_is_refused_and_the_key_stays_home() {
        let (err, received, heads) = solve_through_a_login_redirect("http").await;
        assert!(received.is_empty(), "the other host was reached: {received:?}");
        assert!(err.contains("Login request failed"), "{err}");
        assert_eq!(heads.len(), 1, "{heads:?}");
        assert!(heads[0].contains("secret-nova-key"), "{heads:?}");
    }

    #[tokio::test]
    async fn a_login_redirected_to_another_host_over_https_is_refused() {
        let (err, received, _) = solve_through_a_login_redirect("https").await;
        assert!(received.is_empty(), "the other host was reached: {received:?}");
        assert!(err.contains("Login request failed"), "{err}");
    }

    #[tokio::test]
    async fn the_login_carries_the_app_user_agent() {
        let heads = Arc::new(Mutex::new(Vec::new()));
        let api_url = serve_a_login_redirect(|| "https://localhost:9/api/login".to_string(), Arc::clone(&heads));
        let dir = tempfile::tempdir().unwrap();
        let config = SolveConfig { timeout_secs: 20, ..solve_config(api_url) };
        let _ = solve_astrometry_net(&upload_fixture(&dir), 1024, 683, &config, None, &never_cancelled, &ignore_stage).await;
        let heads = heads.lock().unwrap().clone();
        let agent = heads
            .first()
            .and_then(|head| {
                head.lines()
                    .find_map(|line| line.to_ascii_lowercase().strip_prefix("user-agent:").map(|v| v.trim().to_string()))
            })
            .unwrap_or_default();
        assert!(agent.starts_with("astroburst/"), "{heads:?}");
    }

    #[test]
    fn redirects_stay_on_the_configured_host_over_https_within_three_hops() {
        let home = Some("nova.astrometry.net");
        let url = |text: &str| reqwest::Url::parse(text).unwrap();
        assert!(redirect_allowed(home, &url("https://nova.astrometry.net/api/login"), 1));
        assert!(redirect_allowed(home, &url("https://NOVA.astrometry.net/api/login"), 3));
        assert!(!redirect_allowed(home, &url("https://nova.astrometry.net/api/login"), 4));
        assert!(!redirect_allowed(home, &url("http://nova.astrometry.net/api/login"), 1));
        assert!(!redirect_allowed(home, &url("https://evil.example/api/login"), 1));
        assert!(!redirect_allowed(home, &url("https://nova.astrometry.net.evil.example/api/login"), 1));
        assert!(!redirect_allowed(None, &url("https://nova.astrometry.net/api/login"), 1));
    }

    #[test]
    fn the_redirect_home_is_the_host_of_the_configured_address() {
        assert_eq!(api_host("https://nova.astrometry.net").as_deref(), Some("nova.astrometry.net"));
        assert_eq!(api_host("  https://Nova.Astrometry.net:8443/api/  ").as_deref(), Some("nova.astrometry.net"));
        assert_eq!(api_host("not a url"), None);
    }

    #[test]
    fn an_annotation_with_an_empty_name_keeps_no_name() {
        let parsed = parse_annotations(&json!({"annotations": [
            {"type": "HIP", "names": [""], "pixelx": 899.9, "pixely": 485.7, "radius": 0},
            {"type": "tycho2", "names": ["Tycho-2 5689-251-1", " "], "pixelx": 94.3, "pixely": 1065.0, "radius": 0},
        ]}));
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].names.is_empty(), "{:?}", parsed[0].names);
        assert_eq!(parsed[1].names, vec!["Tycho-2 5689-251-1".to_string()]);
    }

    #[test]
    fn the_first_positive_job_id_is_taken() {
        assert_eq!(first_job_id(&serde_json::json!({ "jobs": [null, 0, 42, 43] })), Some(42));
        assert_eq!(first_job_id(&serde_json::json!({ "jobs": [] })), None);
        assert_eq!(first_job_id(&serde_json::json!({})), None);
    }

    #[test]
    fn invalid_json_error_truncates_on_a_char_boundary() {
        let body = format!("<html>{}\u{2014}{}</html>", "a".repeat(193), "b".repeat(300));
        assert!(!body.is_char_boundary(200), "the em dash must straddle byte 200");
        let err = parse_json_body(&body, "Calibration").unwrap_err();
        let text = format!("{:#}", err);
        assert!(text.starts_with("Calibration: invalid JSON -- <html>"), "{text}");
        assert!(text.contains('\u{2014}'), "{text}");
        assert!(!text.contains(&"b".repeat(200)), "the snippet is capped: {text}");

        assert_eq!(char_prefix("abc", 8), "abc");
        assert_eq!(char_prefix("\u{e9}\u{e9}\u{e9}", 2), "\u{e9}\u{e9}");
        assert_eq!(char_prefix("", 3), "");
    }
}
