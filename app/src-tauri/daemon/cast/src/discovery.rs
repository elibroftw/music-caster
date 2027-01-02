use std::collections::BTreeMap;
use std::net::SocketAddrV4;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::sync::watch;
use uuid::Uuid;

const SERVICE: &str = "_googlecast._tcp.local.";

struct Device {
  id: String,
  name: String,
  address: SocketAddrV4,
}

// Use DNS service names for removals, and Cast IDs for selection. Multiple
// speaker groups can advertise the same IPv4 address on different ports.
type Registry = BTreeMap<String, Device>;

pub(super) struct Discovery {
  daemon: ServiceDaemon,
  registry: watch::Receiver<Registry>,
  refresh: watch::Sender<()>,
}

impl Discovery {
  pub fn new() -> Result<(Self, impl Future<Output = ()> + Send + 'static), String> {
    let (refresh, mut restart) = watch::channel(());
    let (entries, registry) = watch::channel(Registry::new());
    let daemon = ServiceDaemon::new().map_err(|e| e.to_string())?;
    let this = Self {
      daemon,
      registry,
      refresh,
    };
    let browser = this.daemon.clone();
    let mut events = browser.browse(SERVICE).map_err(|e| e.to_string())?;
    let task = async move {
      loop {
        tokio::select! {
          Ok(event) = events.recv_async() => {
            entries.send_modify(|devices| update(devices, event));
            continue;
          }
          result = restart.changed() => if result.is_err() { break },
          else => break,
        }
        // A new browse replaces the subscription and replays the current cache.
        if let Ok(next) = browser.browse(SERVICE) {
          events = next;
          entries.send_modify(Registry::clear);
        }
      }
    };
    Ok((this, task))
  }

  pub fn refresh(&self) -> Result<(), String> {
    self.refresh.send(()).map_err(|e| e.to_string())
  }

  pub fn devices(&self) -> BTreeMap<String, String> {
    self
      .registry
      .borrow()
      .values()
      .map(|d| (d.id.clone(), d.name.clone()))
      .collect()
  }

  pub fn address(&self, id: &str) -> Result<SocketAddrV4, String> {
    self
      .registry
      .borrow()
      .values()
      .find(|d| d.id == id)
      .map(|d| d.address)
      .ok_or_else(|| "Cast receiver unavailable".into())
  }
}

impl Drop for Discovery {
  fn drop(&mut self) {
    let _ = self.daemon.shutdown();
  }
}

fn update(devices: &mut Registry, event: ServiceEvent) {
  match event {
    ServiceEvent::ServiceResolved(info) => {
      let Some(id) = info
        .get_property_val_str("id")
        .and_then(|s| Uuid::try_parse(s).ok())
      else {
        return;
      };
      let Some(ip) = info.get_addresses_v4().into_iter().min() else {
        return;
      };
      let name = info
        .get_property_val_str("fn")
        .unwrap_or(info.get_fullname());
      devices.insert(
        info.get_fullname().to_owned(),
        Device {
          id: id.to_string(),
          name: name.to_owned(),
          address: SocketAddrV4::new(ip, info.get_port()),
        },
      );
    }
    ServiceEvent::ServiceRemoved(_, fullname) => {
      devices.remove(&fullname);
    }
    _ => {}
  }
}
#[cfg(test)]
mod tests {
  use super::*;
  use mdns_sd::ServiceInfo;

  fn announce(devices: &mut Registry, name: &str, id: &str, port: u16) -> String {
    let service = ServiceInfo::new(
      SERVICE,
      name,
      "test.local.",
      "192.0.2.1",
      port,
      &[("id", id), ("fn", name)][..],
    )
    .unwrap()
    .as_resolved_service();
    let key = service.get_fullname().to_owned();
    update(devices, ServiceEvent::ServiceResolved(Box::new(service)));
    key
  }

  #[test]
  fn resolves_python_ids_and_groups_sharing_an_address() {
    let mut devices = Registry::new();
    let kitchen = announce(
      &mut devices,
      "Kitchen",
      "AABBCCDD00112233445566778899AABB",
      8009,
    );
    let group = announce(
      &mut devices,
      "Home",
      "fedcba98-7654-3210-1234-56789abcdef0",
      32001,
    );
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[&kitchen].id, "aabbccdd-0011-2233-4455-66778899aabb");
    assert_eq!(devices[&group].name, "Home");
    assert_eq!(devices[&group].address.port(), 32001);
    update(
      &mut devices,
      ServiceEvent::ServiceRemoved(SERVICE.into(), group),
    );
    assert_eq!(devices.len(), 1);
    assert!(devices.contains_key(&kitchen));
  }

  #[test]
  fn ignores_unusable_device_ids() {
    let mut devices = Registry::new();
    announce(&mut devices, "Not a Cast receiver", "0", 8009);
    assert!(devices.is_empty());
  }
}
