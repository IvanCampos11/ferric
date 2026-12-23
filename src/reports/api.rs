//! Problem report endpoints under `/api/v1/client`. See `docs/client-api.md`
//! ("Problem reports").
//!
//! * `POST /reports`: any paired client sends a report.
//! * `GET /problems` and `GET /problems/<id>`: admins' clients (and scripts
//!   using an admin client token) read the grouped problems.

use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::serde::json::Json;
use rocket::{get, post, routes, Route, State};
use serde::Serialize;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

use super::{GroupFilter, NewReport, ProblemGroup, ProblemReport, ReportLogs, MAX_BODY_KIB};
use crate::clients::api::ClientAuth;
use crate::error::{Error, Result};
use crate::state::AppState;
use crate::uploads::api::AdminClient;

/// Reports per problem in `GET /problems/<id>`, each with its logs.
const DETAIL_REPORTS: i64 = 10;

pub fn routes() -> Vec<Route> {
    routes![send_report, list_problems, problem_detail]
}

fn ensure_enabled(state: &AppState) -> Result<()> {
    if state.config.reports.enabled {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

/// Store a report. `204` also for a report the server already has, so a
/// client can always resend after a timeout.
#[post("/reports", data = "<body>")]
pub async fn send_report(
    state: &State<AppState>,
    auth: ClientAuth,
    body: Data<'_>,
) -> Result<Status> {
    ensure_enabled(state)?;
    state.limits.reports.check(&auth.client.id)?;
    let bytes = body.open(MAX_BODY_KIB.kibibytes()).into_bytes().await?;
    if !bytes.is_complete() {
        return Err(Error::bad_request(format!(
            "the report is larger than {MAX_BODY_KIB} KiB"
        )));
    }
    let report: NewReport = serde_json::from_slice(&bytes)
        .map_err(|error| Error::bad_request(format!("invalid report: {error}")))?;
    super::record(state, &auth.user.id, &auth.client.id, report.clean()?).await?;
    Ok(Status::NoContent)
}

#[derive(Serialize)]
pub struct ProblemsResponse {
    problems: Vec<ProblemDto>,
}

#[derive(Serialize)]
pub struct ProblemDto {
    #[serde(flatten)]
    group: ProblemGroup,
    /// Plain-language name of `kind`.
    title: String,
}

impl From<ProblemGroup> for ProblemDto {
    fn from(group: ProblemGroup) -> Self {
        ProblemDto {
            title: super::kind_label(&group.kind).to_string(),
            group,
        }
    }
}

/// Problems, most recently seen first. `since` (RFC 3339) returns only
/// problems that received a report after it, so a script can poll with the
/// newest `last_seen_at` it has seen. Resolved ones only with
/// `resolved=true`.
#[get("/problems?<since>&<resolved>&<limit>")]
pub async fn list_problems(
    state: &State<AppState>,
    _admin: AdminClient,
    since: Option<&str>,
    resolved: Option<bool>,
    limit: Option<i64>,
) -> Result<Json<ProblemsResponse>> {
    ensure_enabled(state)?;
    let since = since
        .map(|text| OffsetDateTime::parse(text, &Rfc3339).map(|at| at.to_offset(UtcOffset::UTC)))
        .transpose()
        .map_err(|_| Error::bad_request("since must be an RFC 3339 timestamp"))?;
    let filter = GroupFilter {
        resolved: resolved.unwrap_or(false),
        since,
        limit: limit.unwrap_or(100),
    };
    let problems = super::list_groups(&state.pool, &filter)
        .await?
        .into_iter()
        .map(ProblemDto::from)
        .collect();
    Ok(Json(ProblemsResponse { problems }))
}

#[derive(Serialize)]
pub struct ProblemDetailResponse {
    problem: ProblemDto,
    /// Newest first, at most 10, each with its log excerpts.
    reports: Vec<ReportDto>,
}

#[derive(Serialize)]
pub struct ReportDto {
    #[serde(flatten)]
    report: ProblemReport,
    #[serde(flatten)]
    logs: ReportLogs,
}

#[get("/problems/<id>")]
pub async fn problem_detail(
    state: &State<AppState>,
    _admin: AdminClient,
    id: &str,
) -> Result<Json<ProblemDetailResponse>> {
    ensure_enabled(state)?;
    let group = super::get_group(&state.pool, id).await?;
    let mut reports = Vec::new();
    for report in super::list_reports(&state.pool, id, DETAIL_REPORTS).await? {
        let logs = super::report_logs(&state.pool, id, &report.id).await?;
        reports.push(ReportDto { report, logs });
    }
    Ok(Json(ProblemDetailResponse {
        problem: group.into(),
        reports,
    }))
}
