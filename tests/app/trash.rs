//! The trash: deleted games and users are hidden, can be restored, and are
//! removed for good once they have been in the trash long enough.

use ferric::{auth, library};
use rocket::http::Status;

use super::saves::{setup, upload, zip};
use super::{bearer, location, TestApp};

async fn count(app: &TestApp, table: &str) -> i64 {
    let query = match table {
        "games" => "SELECT COUNT(*) FROM games",
        "save_snapshots" => "SELECT COUNT(*) FROM save_snapshots",
        _ => "SELECT COUNT(*) FROM deleted_save_objects",
    };
    sqlx::query_scalar(query)
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

/// Pretend everything in the trash was deleted long ago.
async fn age_trash(app: &TestApp) {
    for query in [
        "UPDATE games SET deleted_at = '2020-01-01 00:00:00+00:00' WHERE deleted_at IS NOT NULL",
        "UPDATE users SET deleted_at = '2020-01-01 00:00:00+00:00' WHERE deleted_at IS NOT NULL",
    ] {
        sqlx::query(query).execute(&app.pool).await.unwrap();
    }
}

#[rocket::async_test]
async fn deleted_game_waits_in_the_trash_with_its_saves() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let (status, _) = upload(&app, &token, &game_id, "", &zip("save")).await;
    assert_eq!(status, Status::Created);
    let slug = library::get_game(&app.pool, &game_id).await.unwrap().slug;

    // The confirmation says what goes with the game.
    let (_, page) = app
        .get_text(&format!("/admin/games/{game_id}?tab=settings"))
        .await;
    assert!(page.contains("1 cloud save from 1 player"), "{page}");

    let uri = format!("/admin/games/{game_id}/delete");
    let response = app.post_form(&uri, &[("confirm", &slug)]).await;
    assert_eq!(location(&response), "/admin/games");

    // Hidden from players and the library, but nothing is lost.
    assert!(library::list_games(&app.pool, true)
        .await
        .unwrap()
        .is_empty());
    let (status, _) = app.get_text(&format!("/games/{slug}")).await;
    assert_eq!(status, Status::NotFound);
    let response = app
        .client
        .get(format!("/api/v1/client/games/{game_id}"))
        .header(bearer(&token))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NotFound);
    assert_eq!(count(&app, "save_snapshots").await, 1);
    let (_, trash) = app.get_text("/admin/trash").await;
    assert!(trash.contains("1 from 1 player"), "{trash}");

    // Restoring brings it back with its saves.
    let response = app
        .post_form(&format!("/admin/trash/games/{game_id}/restore"), &[])
        .await;
    assert_eq!(location(&response), format!("/admin/games/{game_id}"));
    assert_eq!(
        library::list_games(&app.pool, false).await.unwrap().len(),
        1
    );
    assert_eq!(count(&app, "save_snapshots").await, 1);

    // After the retention window the cleanup removes it, and its save files
    // then follow the usual retention of deleted saves.
    app.post_form(&uri, &[("confirm", &slug)]).await;
    let removed = library::trash::purge_due(&app.pool, &app.config(), &app.stores(), 30)
        .await
        .unwrap();
    assert_eq!(removed, 0, "deleted just now");
    age_trash(&app).await;
    let removed = library::trash::purge_due(&app.pool, &app.config(), &app.stores(), 30)
        .await
        .unwrap();
    assert_eq!(removed, 1);
    assert_eq!(count(&app, "games").await, 0);
    assert_eq!(count(&app, "save_snapshots").await, 0);
    assert_eq!(count(&app, "deleted_save_objects").await, 1);
}

#[rocket::async_test]
async fn deleting_a_game_can_be_removed_now() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let slug = library::get_game(&app.pool, &game_id).await.unwrap().slug;

    // Only games in the trash can be removed this way.
    let purge = format!("/admin/trash/games/{game_id}/purge");
    let response = app.post_form(&purge, &[]).await;
    assert_eq!(location(&response), "/admin/trash");
    assert_eq!(count(&app, "games").await, 1);

    app.post_form(
        &format!("/admin/games/{game_id}/delete"),
        &[("confirm", &slug)],
    )
    .await;
    app.post_form(&purge, &[]).await;
    assert_eq!(count(&app, "games").await, 0);
}

#[rocket::async_test]
async fn deleted_user_is_signed_out_and_can_be_restored() {
    let app = TestApp::new().await;
    let admin = app.user("admin", true).await;
    let member = app.user("casey", false).await;
    app.login("admin").await;

    let (_, page) = app
        .get_text(&format!("/admin/users/{}/delete", member.id))
        .await;
    assert!(page.contains("Delete user casey"), "{page}");

    // Not yourself.
    let response = app
        .post_form(&format!("/admin/users/{}/delete", admin.id), &[])
        .await;
    assert_eq!(location(&response), "/admin/users");
    assert!(auth::find_user(&app.pool, &admin.id)
        .await
        .unwrap()
        .is_some_and(|user| !user.is_disabled()));

    let uri = format!("/admin/users/{}/delete", member.id);
    let response = app.post_form(&uri, &[]).await;
    assert_eq!(location(&response), "/admin/users");
    let (_, users) = app.get_text("/admin/users").await;
    assert!(!users.contains("casey"), "{users}");
    let (_, trash) = app.get_text("/admin/trash").await;
    assert!(trash.contains("casey"), "{trash}");
    let user = auth::find_user(&app.pool, &member.id)
        .await
        .unwrap()
        .unwrap();
    assert!(user.is_disabled());

    let response = app
        .post_form(&format!("/admin/trash/users/{}/restore", member.id), &[])
        .await;
    assert_eq!(location(&response), "/admin/users");
    let user = auth::find_user(&app.pool, &member.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!user.is_disabled());

    // Removed for good after the retention window.
    app.post_form(&uri, &[]).await;
    assert_eq!(auth::trash::purge_due(&app.pool, 30).await.unwrap(), 0);
    age_trash(&app).await;
    assert_eq!(auth::trash::purge_due(&app.pool, 30).await.unwrap(), 1);
    assert!(auth::find_user(&app.pool, &member.id)
        .await
        .unwrap()
        .is_none());
}
