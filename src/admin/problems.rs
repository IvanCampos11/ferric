//! Problems reported by desktop clients, grouped by cause (see `reports`).

use rocket::request::FlashMessage;
use rocket::{get, post, State};
use rocket_dyn_templates::{context, Template};

use crate::auth::AdminUser;
use crate::error::Result;
use crate::reports::{self, GroupFilter};
use crate::state::AppState;
use crate::web::{flash_success, flash_view, FormResult};

/// Reports listed on a problem's page.
const PAGE_REPORTS: i64 = 50;

#[get("/admin/problems?<resolved>")]
pub async fn problems_page(
    state: &State<AppState>,
    admin: AdminUser,
    resolved: Option<bool>,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let resolved = resolved.unwrap_or(false);
    let groups = reports::list_groups(
        &state.pool,
        &GroupFilter {
            resolved,
            since: None,
            limit: 500,
        },
    )
    .await?;
    let groups: Vec<_> = groups
        .into_iter()
        .filter(|group| resolved == group.resolved_at.is_some())
        .map(|group| {
            let label = reports::kind_label(&group.kind).to_string();
            context! { label, problem: group }
        })
        .collect();
    Ok(Template::render(
        "admin/problems",
        context! {
            title: "Problems",
            section: "problems",
            user: &admin.0,
            resolved,
            groups,
            enabled: state.config.reports.enabled,
            keep_days: state.config.reports.keep_days,
            flash: flash_view(flash),
        },
    ))
}

#[get("/admin/problems/<id>?<report>")]
pub async fn problem_page(
    state: &State<AppState>,
    admin: AdminUser,
    id: &str,
    report: Option<&str>,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let group = reports::get_group(&state.pool, id).await?;
    let list = reports::list_reports(&state.pool, id, PAGE_REPORTS).await?;
    let selected = report
        .and_then(|wanted| list.iter().find(|r| r.id == wanted))
        .or(list.first())
        .cloned();
    let logs = match &selected {
        Some(report) => reports::report_logs(&state.pool, id, &report.id).await?,
        None => Default::default(),
    };
    let label = reports::kind_label(&group.kind).to_string();
    Ok(Template::render(
        "admin/problem",
        context! {
            title: "Problem",
            section: "problems",
            user: &admin.0,
            label,
            problem: group,
            reports: list,
            selected,
            logs,
            flash: flash_view(flash),
        },
    ))
}

#[post("/admin/problems/<id>/resolve")]
pub async fn resolve_problem(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    reports::set_resolved(&state.pool, id, true).await?;
    flash_success(
        "/admin/problems",
        "Marked as resolved. It reopens if a device reports it again.",
    )
}

#[post("/admin/problems/<id>/reopen")]
pub async fn reopen_problem(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    reports::set_resolved(&state.pool, id, false).await?;
    flash_success(format!("/admin/problems/{id}"), "Reopened.")
}
