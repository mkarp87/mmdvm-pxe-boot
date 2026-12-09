//! Device groups: a name, an optional boot image and members. A member
//! without its own image pin boots the group's image; a group without an
//! image leaves each member on the active image for its role.

use std::collections::HashMap;

use axum::extract::{Form, Path, Query, State};
use axum::response::IntoResponse;
use maud::html;

use super::auth::Admin;
use super::layout::{badge, shell};
use super::{back, nav, Msg, PageResult};
use crate::images::Images;
use crate::AppState;

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 40
}

pub async fn page(
    State(state): State<AppState>,
    Admin(user): Admin,
    Query(q): Query<Msg>,
) -> PageResult {
    let groups = state.db.groups()?;
    let devices = state.db.devices()?;
    let images = Images::new(&state.data_dir).list();
    let body = html! {
        div.crumb { "groups" }
        h1 { "Device groups" }
        p.sub { "Group devices (a pilot group, MMDVM, NanoPi, FlightAware, ...) and choose the boot image for each group. A device's own pin on its page overrides its group. A group with no image leaves each member on the active image for its role." }

        @if groups.is_empty() {
            p.notice.info { "No groups yet. Devices use the active image for their role until you add one." }
        }

        @for g in &groups {
            @let members: Vec<_> = devices.iter().filter(|d| d.group_id == Some(g.id)).collect();
            @let missing_roles: Vec<String> = match g.image.as_ref().and_then(|v| images.iter().find(|i| &i.version == v)) {
                Some(i) => {
                    let mut v: Vec<String> = members.iter().map(|d| d.config.role.as_str()).filter(|r| !i.manifest.runs(r)).map(String::from).collect();
                    v.sort();
                    v.dedup();
                    v
                }
                None => Vec::new(),
            };
            form.card.pad method="post" action={"/groups/" (g.id)} style="display:flex;flex-direction:column;gap:12px" {
                div.head {
                    h2 { (g.name) }
                    span { (badge("", &format!("{} device{}", members.len(), if members.len() == 1 { "" } else { "s" }))) }
                }
                div.fields {
                    label.field { span { "Name" } input type="text" name="name" value=(g.name) required maxlength="40"; }
                    label.field {
                        span { "Boot image" }
                        select name="image" {
                            option value="" selected[g.image.is_none()] { "Active image for each member's role" }
                            @for i in &images {
                                option value=(i.version) selected[g.image.as_deref() == Some(i.version.as_str())] {
                                    (i.version) " (" (dmrboot_core::DeviceRole::parse(&i.manifest.kind()).map(|r| r.label()).unwrap_or("?")) ")"
                                }
                            }
                        }
                    }
                    label.field.l { span { "Notes" } input type="text" name="notes" value=(g.notes) maxlength="200"; }
                }
                @if !missing_roles.is_empty() {
                    p.notice.warn { "That image cannot run every member's role (" (missing_roles.join(", ")) "). Those members will not start their programs." }
                }
                details open[members.is_empty()] {
                    summary { "Members" }
                    div style="display:flex;flex-direction:column;gap:4px;margin-top:8px" {
                        @for d in &devices {
                            label.check {
                                input type="checkbox" name={"m" (d.id)} checked[d.group_id == Some(g.id)];
                                span.mono { (d.config.hostname) }
                                span.muted.small { " " (d.config.role.label())
                                    @if let Some(other) = d.group_id.filter(|x| *x != g.id).and_then(|x| groups.iter().find(|y| y.id == x)) { " · now in " (other.name) }
                                    @if let Some(p) = &d.image_pin { " · pinned to " (p) " (overrides the group)" }
                                }
                            }
                        }
                    }
                }
                div.actions {
                    button.btn.primary type="submit" name="action" value="save" { "Save" }
                    button.btn.danger type="submit" name="action" value="delete" onclick="return confirm('Delete this group? Members stay as they are, without a group.')" { "Delete group" }
                }
            }
        }

        form.card.pad method="post" action="/groups" {
            h2 { "New group" }
            div.fields {
                label.field { span { "Name" } input type="text" name="name" required maxlength="40" placeholder="pilot"; }
                label.field.l { span { "Notes" } input type="text" name="notes" maxlength="200"; }
            }
            div.actions { button.btn type="submit" { "Add group" } }
        }
    };
    Ok(shell(
        "Device groups",
        &nav(&state, &user.username, "groups"),
        q.get(),
        body,
    )
    .into_response())
}

pub async fn add(
    State(state): State<AppState>,
    Admin(user): Admin,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let name = f.get("name").map(|s| s.trim()).unwrap_or("");
    if !valid_name(name) {
        return Ok(back("/groups", "Name: 1 to 40 characters."));
    }
    let notes = f.get("notes").map(|s| s.trim()).unwrap_or("");
    if state.db.add_group(name, notes).is_err() {
        return Ok(back("/groups", "A group with that name already exists."));
    }
    state.db.audit(&user.username, "added device group", name);
    Ok(back(
        "/groups",
        "Group added. Pick its image and members below.",
    ))
}

pub async fn save(
    State(state): State<AppState>,
    Admin(user): Admin,
    Path(id): Path<i64>,
    Form(f): Form<HashMap<String, String>>,
) -> PageResult {
    let Some(g) = state.db.group(id) else {
        return Ok(back("/groups", "No such group."));
    };
    if f.get("action").map(String::as_str) == Some("delete") {
        state.db.delete_group(id)?;
        state
            .db
            .audit(&user.username, "deleted device group", &g.name);
        return Ok(back(
            "/groups",
            "Group deleted; its members have no group now.",
        ));
    }
    let name = f.get("name").map(|s| s.trim()).unwrap_or("");
    if !valid_name(name) {
        return Ok(back("/groups", "Name: 1 to 40 characters."));
    }
    let image = f
        .get("image")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && Images::new(&state.data_dir).dir(s).is_some());
    let notes = f.get("notes").map(|s| s.trim()).unwrap_or("");
    if state.db.update_group(id, name, image, notes).is_err() {
        return Ok(back("/groups", "A group with that name already exists."));
    }
    // Membership: ticked devices join; unticked members leave.
    let mut moved = 0;
    for d in state.db.devices()? {
        let ticked = f.contains_key(&format!("m{}", d.id));
        if ticked && d.group_id != Some(id) {
            state.db.set_device_group(d.id, Some(id))?;
            moved += 1;
        } else if !ticked && d.group_id == Some(id) {
            state.db.set_device_group(d.id, None)?;
            moved += 1;
        }
    }
    state.db.audit(
        &user.username,
        "saved device group",
        &format!(
            "{name}: image {}, {moved} membership changes",
            image.unwrap_or("by role")
        ),
    );
    Ok(back(
        "/groups",
        "Saved. Members boot the group's image on their next reboot.",
    ))
}
