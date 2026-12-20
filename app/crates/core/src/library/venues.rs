use std::future::Future;

use luma_lib::dispatch::handlers::{self, mvr};
use luma_lib::models::folders::Folder;
use luma_lib::models::venues::{Venue, VenueMember};
use luma_scene::environment::{VenueEnvironment, VenueHaze};

use super::{Library, LibraryError};

impl Library {
    pub fn prepare_mvr(
        &self,
        request: mvr::Request,
    ) -> impl Future<Output = Result<mvr::Prepared, LibraryError>> + use<> {
        self.call("prepare_mvr", move |services| async move {
            mvr::prepare(&services, request).await
        })
    }

    pub fn finish_mvr(
        &self,
        reviewed: mvr::Prepared,
    ) -> impl Future<Output = Result<mvr::Finished, LibraryError>> + use<> {
        self.call("finish_mvr", move |services| async move {
            mvr::finish(&services, reviewed).await
        })
    }

    /// Every venue in the library, newest activity first.
    pub fn venues(&self) -> impl Future<Output = Result<Vec<Venue>, LibraryError>> + use<> {
        self.call("list_venues", |services| async move {
            handlers::venues::list_venues(&services).await
        })
    }

    /// Not a graph verb — nothing moves — so it answers with nothing and the
    /// caller re-reads the rig, which is where the environment arrives from in
    /// the first place ([`Rig::environment`](super::Rig::environment)).
    pub fn set_venue_environment(
        &self,
        venue_id: &str,
        environment: VenueEnvironment,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("set_venue_environment", move |services| async move {
            handlers::venues::set_venue_environment(&services, venue_id, environment).await
        })
    }

    /// A sibling of [`Self::set_venue_environment`] in every respect, including
    /// answering with nothing — the value comes back on the next rig read
    /// ([`Rig::haze`](super::Rig::haze)). The march's cost (`steps`, `resolution`) is deliberately
    /// not here: that is local, and [`VenueHaze`] says why.
    pub fn set_venue_haze(
        &self,
        venue_id: &str,
        haze: VenueHaze,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("set_venue_haze", move |services| async move {
            handlers::venues::set_venue_haze(&services, venue_id, haze).await
        })
    }

    pub fn create_venue(
        &self,
        name: &str,
        description: Option<&str>,
    ) -> impl Future<Output = Result<Venue, LibraryError>> + use<> {
        let (name, description) = (name.to_owned(), description.map(str::to_owned));
        self.call("create_venue", |services| async move {
            handlers::venues::create_venue(&services, name, description).await
        })
    }

    /// A new venue of this account's with the demo rig in it: a stage, its
    /// lights and their groups.
    pub fn create_demo_venue(&self) -> impl Future<Output = Result<Venue, LibraryError>> + use<> {
        self.call("create_demo_venue", |services| async move {
            handlers::venues::create_demo_venue(&services).await
        })
    }

    /// Owner only.
    pub fn rotate_share_code(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<String, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("rotate_share_code", |services| async move {
            handlers::venues::rotate_share_code(&services, venue_id).await
        })
    }

    /// Owner only.
    pub fn revoke_share_code(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("revoke_share_code", |services| async move {
            handlers::venues::revoke_share_code(&services, venue_id).await
        })
    }

    /// Who can open the venue, owner first. Owner only.
    pub fn venue_members(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<Vec<VenueMember>, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("list_venue_members", |services| async move {
            handlers::venues::list_venue_members(&services, venue_id).await
        })
    }

    /// Owner only.
    pub fn remove_venue_member(
        &self,
        venue_id: &str,
        uid: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, uid) = (venue_id.to_owned(), uid.to_owned());
        self.call("remove_venue_member", |services| async move {
            handlers::venues::remove_venue_member(&services, venue_id, uid).await
        })
    }

    /// Redeem a share code, answering with the id of the venue it admits
    /// this account to. Its rows follow by download — see
    /// [`Self::joined_venue`].
    pub fn join_venue(
        &self,
        code: &str,
    ) -> impl Future<Output = Result<String, LibraryError>> + use<> {
        let code = code.to_owned();
        let offline = !self.cloud;
        self.call("join_venue", move |services| async move {
            if offline {
                return Err(super::offline());
            }
            handlers::venues::join_venue(&services, code).await
        })
    }

    /// A joined venue once it has downloaded far enough to open, `None`
    /// while it is still on its way.
    pub fn joined_venue(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<Option<Venue>, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("joined_venue", |services| async move {
            handlers::venues::joined_venue(&services, venue_id).await
        })
    }

    /// The venue's folders, by name, each with the tracks it holds.
    pub fn folders(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<Vec<Folder>, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("list_folders", |services| async move {
            handlers::folders::list_folders(&services, venue_id).await
        })
    }

    pub fn create_folder(
        &self,
        venue_id: &str,
        name: &str,
    ) -> impl Future<Output = Result<Folder, LibraryError>> + use<> {
        let (venue_id, name) = (venue_id.to_owned(), name.to_owned());
        self.call("create_folder", |services| async move {
            handlers::folders::create_folder(&services, venue_id, name).await
        })
    }

    pub fn rename_folder(
        &self,
        folder_id: &str,
        name: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (folder_id, name) = (folder_id.to_owned(), name.to_owned());
        self.call("rename_folder", |services| async move {
            handlers::folders::rename_folder(&services, folder_id, name).await
        })
    }

    pub fn delete_folder(
        &self,
        folder_id: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let folder_id = folder_id.to_owned();
        self.call("delete_folder", |services| async move {
            handlers::folders::delete_folder(&services, folder_id).await
        })
    }

    pub fn set_folder_track(
        &self,
        folder_id: &str,
        track_id: &str,
        linked: bool,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (folder_id, track_id) = (folder_id.to_owned(), track_id.to_owned());
        self.call("set_folder_track", move |services| async move {
            handlers::folders::set_folder_track(&services, folder_id, track_id, linked).await
        })
    }
}
