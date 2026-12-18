pub mod types;
pub mod math;
pub mod infra;
pub mod core;
pub mod service;

#[cfg(feature = "tauri")]
mod cmd;

#[cfg(feature = "tauri")]
use tauri::Manager;

#[cfg(feature = "tauri")]
fn urlencoding_decode(input: &str) -> String {
    let mut result = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(
                &input[i + 1..i + 3], 16
            ) {
                result.push(byte);
                i += 3;
                continue;
            }
        }
        result.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&result).to_string()
}

#[cfg(feature = "tauri")]
fn asset_roots(app: &tauri::AppHandle) -> Vec<std::path::PathBuf> {
    let paths = app.path();
    let mut roots: Vec<std::path::PathBuf> = [paths.app_data_dir(), paths.app_local_data_dir()]
        .into_iter()
        .filter_map(Result::ok)
        .collect();
    roots.extend(crate::infra::net::paths::try_data_root().ok());
    roots.push(crate::infra::net::paths::cache_root());
    roots
}

#[cfg(feature = "tauri")]
fn read_asset(app: &tauri::AppHandle, path: &str) -> Option<Vec<u8>> {
    let scope = app.asset_protocol_scope();
    let config_dir = crate::infra::config::config_dir().ok();
    let served = crate::infra::app::asset_scope::asset_path_allowed(
        std::path::Path::new(path),
        &asset_roots(app),
        config_dir.as_deref(),
        |candidate| scope.is_allowed(candidate),
    )?;
    std::fs::read(served).ok()
}

#[cfg(feature = "tauri")]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    crate::core::astrometry::catalog_disk::init_from_env();
    crate::core::astrometry::catalog::init_vizier_url_from_env();
    #[cfg(feature = "mast")]
    crate::infra::mast::settings::init_from_env();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_opener::init())

        .register_asynchronous_uri_scheme_protocol("asset", |ctx, request, responder| {
            let raw_path = request.uri().path().to_string();
            let path = urlencoding_decode(&raw_path);

            let path = if cfg!(windows) && path.starts_with('/') {
                path[1..].to_string()
            } else {
                path
            };

            let app = ctx.app_handle().clone();
            let dev_origin = app.config().build.dev_url.as_ref().map(|url| url.origin().ascii_serialization());
            let cors_origin = crate::infra::app::asset_scope::allowed_origin(
                request.headers().get("origin").and_then(|value| value.to_str().ok()),
                dev_origin.as_deref(),
            );

            std::thread::spawn(move || {
                const RETRY_DELAYS: &[u64] = &[100, 300, 800];
                let mut data = read_asset(&app, &path);
                if data.is_none() {
                    for &delay in RETRY_DELAYS {
                        std::thread::sleep(std::time::Duration::from_millis(delay));
                        data = read_asset(&app, &path);
                        if data.is_some() {
                            break;
                        }
                    }
                }

                match data {
                    Some(bytes) => {
                        let mime = if path.ends_with(".png") {
                            "image/png"
                        } else if path.ends_with(".jpg") || path.ends_with(".jpeg") {
                            "image/jpeg"
                        } else if path.ends_with(".webp") {
                            "image/webp"
                        } else {
                            "application/octet-stream"
                        };

                        let mut response = tauri::http::Response::builder()
                            .status(200)
                            .header("Content-Type", mime)
                            .header("Cache-Control", "no-store, must-revalidate");
                        if let Some(origin) = &cors_origin {
                            response = response.header("Access-Control-Allow-Origin", origin.as_str()).header("Vary", "Origin");
                        }
                        responder.respond(response.body(bytes).unwrap());
                    }
                    None => {
                        let response = tauri::http::Response::builder()
                            .status(404)
                            .header("Cache-Control", "no-store")
                            .body(Vec::new())
                            .unwrap();
                        responder.respond(response);
                    }
                }
            });
        })
        .setup(|app| {
            let instance = app
                .path()
                .app_data_dir()
                .ok()
                .map(|data_dir| {
                    let claim = cmd::output::lock_instance_at_launch(&data_dir);
                    (data_dir, claim)
                });
            let holds_instance_lock = instance.as_ref().is_some_and(|(_, claim)| claim.holds_lock());
            if let Ok(log_dir) = app.path().app_log_dir() {
                if let Err(error) = crate::infra::app_log::install(&log_dir, holds_instance_lock) {
                    eprintln!("the log file in {} could not be opened: {error:#}", log_dir.display());
                }
            }
            if let Some((data_dir, claim)) = instance {
                if let Some(owner) = cmd::output::claim_output_at_launch(&data_dir, claim) {
                    app.manage(owner);
                }
            }
            #[cfg(feature = "mast")]
            cmd::mast::install(app);
            #[cfg(desktop)]
            app.handle().plugin(tauri_plugin_updater::Builder::new().build())?;
            app.manage(cmd::workspace::updater::PendingUpdate::default());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            cmd::io::process_fits,
            cmd::io::process_fits_full,
            cmd::io::get_raw_pixels_preview,
            cmd::io::get_raw_rgb_pixels_preview,
            cmd::io::use_rgb_file_as_composite_cmd,
            cmd::io::release_cube_cmd,
            cmd::export::export_fits,
            cmd::export::export_fits_rgb,
            cmd::export::export_png,
            cmd::export::export_rgb_png,
            cmd::export::compress_mef_cmd,
            cmd::compose::lrgb_combine_composite_cmd,
            cmd::metadata::get_header,
            cmd::metadata::get_full_header,
            cmd::metadata::get_fits_extensions,
            cmd::metadata::get_header_by_hdu,
            cmd::metadata::detect_narrowband_filters,
            cmd::analysis::compute_histogram,
            cmd::analysis::compute_fft_spectrum,
            cmd::analysis::detect_stars,
            cmd::analysis::detect_stars_composite,
            cmd::analysis::measure_photometry_cmd,
            cmd::analysis::measure_photometry_batch_cmd,
            cmd::analysis::photometry_gain_model_cmd,
            cmd::analysis::time_series_photometry_cmd,
            cmd::analysis::analyze_subframes_cmd,
            cmd::regions::region_stats_cmd,
            cmd::regions::radial_profile_cmd,
            cmd::regions::line_cut_cmd,
            cmd::regions::sb_profile_cmd,
            cmd::regions::regions_import_cmd,
            cmd::regions::regions_export_cmd,
            cmd::visualization::apply_stf_render,
            cmd::visualization::compute_scale_limits_cmd,
            cmd::visualization::get_colormap_lut_cmd,
            cmd::visualization::probe_pixel_cmd,
            cmd::visualization::pixel_table_cmd,
            cmd::visualization::get_dq_flag_table_cmd,
            cmd::visualization::get_dq_mask_preview,
            cmd::visualization::generate_tiles,
            cmd::visualization::generate_tiles_rgb,
            cmd::stacking::calibrate,
            cmd::stacking::stack,
            cmd::stacking::drizzle_stack,
            cmd::stacking::drizzle_rgb_cmd,
            cmd::stacking::run_pipeline_cmd,
            cmd::stacking::mosaic_estimate_cmd,
            cmd::stacking::mosaic_cmd,
            cmd::compose::restretch_composite_cmd,
            cmd::compose::clear_composite_cache_cmd,
            cmd::compose::export_aligned_channels_cmd,
            cmd::compose::blend_channels_cmd,
            cmd::compose::measure_channel_levels_cmd,
            cmd::compose::align_channels_cmd,
            cmd::compose::align_plan_cmd,
            cmd::compose::channel_overlay_preview_cmd,
            cmd::compose::crop_channels_cmd,
            cmd::compose::detect_crop_bounds_cmd,
            cmd::compose::calibrate_and_scnr_cmd,
            cmd::compose::compute_auto_wb_cmd,
            cmd::compose::reset_wb_cmd,
            cmd::compose::composite_background_cmd,
            cmd::compose::composite_wavelet_denoise_cmd,
            cmd::compose::composite_deconvolve_rl_cmd,
            cmd::compose::composite_estimate_psf_cmd,
            cmd::compose::pixelmath_composite_cmd,
            cmd::compose::composite_chain_reset_cmd,
            cmd::compose::composite_chain_state_cmd,
            cmd::processing::resample_fits_cmd,
            cmd::processing::debayer_fits_cmd,
            cmd::processing::debayer_batch_cmd,
            cmd::processing::extract_cfa_cmd,
            cmd::processing::extract_cfa_batch_cmd,
            cmd::processing::deconvolve_rl_cmd,
            cmd::processing::extract_background_cmd,
            cmd::processing::extract_background_batch_cmd,
            cmd::processing::wavelet_denoise_cmd,
            cmd::processing::apply_arcsinh_stretch_cmd,
            cmd::processing::apply_ghs_stretch_cmd,
            cmd::processing::masked_stretch_cmd,
            cmd::processing::remove_stars_cmd,
            cmd::processing::remove_stars_composite_cmd,
            cmd::processing::arcsinh_stretch_composite_cmd,
            cmd::processing::ghs_stretch_composite_cmd,
            cmd::processing::masked_stretch_composite_cmd,
            cmd::processing::apply_tone_composite_cmd,
            cmd::processing::apply_tone_cmd,
            cmd::processing::transform_geometry_cmd,
            cmd::processing::extract_background_dbe_cmd,
            cmd::processing::lhe_cmd,
            cmd::processing::lhe_composite_cmd,
            cmd::processing::hdrmt_cmd,
            cmd::processing::hdrmt_composite_cmd,
            cmd::pixelmath::pixelmath_cmd,
            cmd::pixelmath::pixelmath_validate_cmd,
            cmd::cosmetic::cosmetic_correct_cmd,
            cmd::cosmetic::cosmetic_correct_batch_cmd,
            cmd::statistics::compute_statistics_cmd,
            cmd::statistics::compute_statistics_composite_cmd,
            cmd::statistics::evaluate_noise_batch_cmd,
            cmd::cube::get_cube_info,
            cmd::cube::get_cube_frame,
            cmd::cube::get_cube_spectrum,
            cmd::cube::get_cube_spectrum_region_cmd,
            cmd::cube::collapse_cube_range_cmd,
            cmd::cube::moment_maps_cmd,
            cmd::line_measure::measure_spectral_line_cmd,
            cmd::linefit::cube_line_fit_cmd,
            cmd::linefit::cube_line_fit_spaxel_cmd,
            cmd::ramp::inspect::ramp_info_cmd,
            cmd::ramp::inspect::ramp_pixel_series_cmd,
            cmd::ramp::inspect::ramp_tables_cmd,
            cmd::ramp::inspect::ramp_frame_cmd,
            cmd::ramp::qslope::ramp_pixel_fit_cmd,
            cmd::ramp::qslope::ramp_quick_slope_cmd,
            cmd::ramp::qslope::ramp_compare_rate_cmd,
            cmd::spectral::spectral_axis_cmd,
            cmd::spectral::radial_velocity_correction_cmd,
            cmd::spectral::read_x1d_spectrum_cmd,
            cmd::spectrum1d::read_spectrum1d_cmd,
            cmd::spectrum1d::probe_spectrum1d_cmd,
            cmd::spectrum1d::read_spectrum_csv_cmd,
            cmd::cutout::export_cutout_cmd,
            cmd::cubeprep::convert_units_cmd,
            cmd::cubeprep::cubeprep_filters_cmd,
            cmd::cubeprep::validate_cubeprep_recipe_cmd,
            cmd::cubeprep::run_cubeprep_recipe_cmd,
            cmd::sagui::inspect_sagui_input_cmd,
            cmd::sagui::inspect_sagui_runtime_cmd,
            cmd::sagui::run_sagui_cmd,
            cmd::sagui::load_sagui_result_cmd,
            cmd::sagui_install::install_sagui_runtime_cmd,
            cmd::cubeprep::crop_set_cmd,
            cmd::cubeprep::align_set_cmd,
            cmd::cubeprep::build_cube_cmd,
            cmd::cubeprep::edit_cube_cmd,
            cmd::cubeprep::load_psfs_cmd,
            cmd::cubeprep::build_kernels_cmd,
            cmd::cubeprep::psf_match_cube_cmd,
            cmd::catalog::catalog_cone_search_cmd,
            cmd::catalog::catalog_crossmatch_cmd,
            cmd::catalog::catalog_export_csv_cmd,
            cmd::catalog_store::catalog_status_cmd,
            cmd::catalog_store::catalog_install_cmd,
            cmd::catalog_store::catalog_use_file_cmd,
            cmd::catalog_store::catalog_use_siril_dir_cmd,
            cmd::catalog_store::catalog_remove_cmd,
            cmd::catalog_store::catalog_zenodo_offer_cmd,
            #[cfg(feature = "net")]
            cmd::sample_data::sample_sets_cmd,
            #[cfg(feature = "net")]
            cmd::sample_data::sample_download_cmd,
            #[cfg(feature = "net")]
            cmd::sample_data::sample_cancel_cmd,
            #[cfg(feature = "net")]
            cmd::sample_data::sample_open_cmd,
            cmd::astrometry::plate_solve_cmd,
            cmd::astrometry::solve_hints_cmd,
            cmd::astrometry::write_solved_wcs_cmd,
            cmd::astrometry::get_wcs_info,
            cmd::astrometry::pixel_to_world_cmd,
            cmd::astrometry::world_to_pixel_cmd,
            cmd::astrometry::sky_separation_cmd,
            cmd::astrometry::check_pointing_overlap_cmd,
            cmd::astrometry::grid_lines_cmd,
            cmd::astrometry::gaia_refine::gaia_refine_wcs_cmd,
            cmd::contours::contour_lines_cmd,
            cmd::psf::estimate_psf_cmd,
            cmd::psf::build_empirical_psf_cmd,
            cmd::spcc::spcc_calibrate_cmd,
            cmd::config::get_config,
            cmd::config::update_config,
            cmd::config::save_api_key,
            cmd::config::get_api_key,
            cmd::synth::generate_synth_cmd,
            cmd::synth::generate_synth_stack_cmd,
            cmd::output::get_output_dir_info,
            cmd::output::cleanup_output_cmd,
            cmd::output::cleanup_history_cmd,
            cmd::workspace::app_log_crash::previous_session_crash_cmd,
            cmd::workspace::updater::updater_check_cmd,
            cmd::workspace::updater::updater_install_cmd,
            cmd::ops::run_op_cmd,
            cmd::ops::history_get_cmd,
            cmd::ops::history_set_head_cmd,
            cmd::ops::history_undo_cmd,
            cmd::ops::history_redo_cmd,
            cmd::ops::history_rerun_cmd,
            cmd::ops::history_rehydrate_cmd,
            cmd::ops::history_delete_branch_cmd,
            cmd::ops::history_copy_to_output_cmd,
            cmd::ops::history_estimate_cmd,
            cmd::ops::history_kernel_cmd,
            cmd::masks::mask_create_cmd,
            cmd::masks::mask_preview_cmd,
            cmd::masks::mask_delete_cmd,
            cmd::masks::mask_export_cmd,
            cmd::output::cancel_progress_cmd,
            cmd::geometry::observation_geometry_cmd,
            cmd::pv::pv_diagram_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_missions_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_probe_mission_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_resolve_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_search_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_image_list_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_thumbnail_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_preview_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_products_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_cancel_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_cache_info_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_cache_clear_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_download_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_download_cancel_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_downloads_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_presets_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_footprints_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_footprints_reg_cmd,
            #[cfg(feature = "mast")]
            cmd::mast::mast_peek_cmd,
            cmd::periodogram::light_curve_periodogram_cmd,
            cmd::periodogram::light_curve_bls_cmd,
            cmd::tables::probe_table_cmd,
            cmd::tables::read_table_cmd,
            cmd::spectrum1d::spectrum1d_tables_cmd,
            cmd::tso::tso_open_cmd,
            cmd::tso::tso_spectrum_cmd,
            cmd::transit::light_curve_transit_fit_cmd,
            cmd::tso::tso_light_curves_cmd,
            cmd::tso::whtlt_import_cmd,
            cmd::tso::tso_whtlt_compare_cmd,
            cmd::tso_transit::tso_transit_spectrum_cmd,
            cmd::analysis::photometry_status_cmd,
            cmd::analysis::image_depth_cmd,
            cmd::resolution::resolution_check_cmd,
            cmd::resolution::image_psf_fwhm_cmd,
            cmd::catalog_compare::catalog_compare_probe_cmd,
            cmd::filters::identify_filter_cmd,
            cmd::analysis::forced_photometry_cmd,
            cmd::companions::set_companion_cmd,
            cmd::companions::clear_companion_cmd,
            cmd::companions::suggest_companions_cmd,
            cmd::companions::set_flag_exclusion_cmd,
            cmd::companions::set_sdss_frame_error_cmd,
            cmd::catalog_compare::catalog_compare_cmd,
        ])
        .run(tauri::generate_context!())
        .expect("error while running AstroBurst");
}
