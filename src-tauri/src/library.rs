//! Keep blocking filesystem work off the window thread. Scans can repair
//! links, so scans and commands that change the library must run in order.
use crate::inventory::Inventory;
use std::sync::Arc;
use tauri::async_runtime::{spawn_blocking, Mutex};

#[cfg_attr(not(test), derive(Default))]
pub(crate) struct Library {
    pub inventory: Arc<Inventory>,
    changes: Arc<Mutex<()>>,
    #[cfg(test)]
    home: Option<std::path::PathBuf>,
}

#[cfg(test)]
impl Default for Library {
    fn default() -> Self {
        Self {
            inventory: Arc::default(),
            changes: Arc::default(),
            home: crate::settings::home_dir(),
        }
    }
}

impl Library {
    pub(crate) async fn change(
        &self,
        path: String,
        agent: Option<&'static str>,
        operation: impl FnOnce(&str) -> Result<String, String> + Send + 'static,
    ) -> Result<String, String> {
        let inventory = self.inventory.clone();
        self.run(move || {
            inventory.require(&path, agent)?;
            operation(&path)
        })
        .await
    }

    pub(crate) async fn run<T: Send + 'static>(
        &self,
        operation: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let permit = self.changes.clone().lock_owned().await;
        #[cfg(test)]
        let home = self.home.clone();
        spawn_blocking(move || {
            // Keep the permit in the worker. Dropping the UI request does
            // not interrupt an in-progress copy or let another scan start.
            let _permit = permit;
            #[cfg(test)]
            let _fixture = TestHome(crate::settings::test_home(home));
            operation()
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

#[cfg(test)]
struct TestHome(Option<std::path::PathBuf>);

#[cfg(test)]
impl Drop for TestHome {
    fn drop(&mut self) {
        crate::settings::test_home(self.0.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;
    use tauri::async_runtime::{block_on, spawn};

    #[test]
    fn a_dropped_request_keeps_exclusive_access_until_the_copy_finishes() {
        let library = Arc::new(Library::default());
        let (entered, ready) = mpsc::channel();
        let (finish, proceed) = mpsc::channel();
        let (events, order) = mpsc::channel();
        let first = library.clone();
        let copied = events.clone();
        let deadline = Duration::from_secs(5);
        let pending = spawn(async move {
            first
                .run(move || {
                    entered.send(std::thread::current().id()).unwrap();
                    proceed.recv_timeout(deadline).unwrap();
                    copied.send("copy").unwrap();
                    Ok(())
                })
                .await
        });
        let thread = ready.recv_timeout(deadline).unwrap();
        assert_ne!(thread, std::thread::current().id());
        drop(pending);
        assert!(library.changes.try_lock().is_err());
        // An independent preview can still run while mutations are locked.
        assert_eq!(block_on(spawn_blocking(|| 42)).unwrap(), 42);
        let next = library.clone();
        let scan = spawn(async move {
            next.run(move || {
                events.send("scan").unwrap();
                Ok(())
            })
            .await
        });
        finish.send(()).unwrap();
        block_on(scan).unwrap().unwrap();
        assert_eq!(order.try_iter().collect::<Vec<_>>(), ["copy", "scan"]);
        assert!(library.changes.try_lock().is_ok());
    }
}
