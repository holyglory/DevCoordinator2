//! A reviewed external controller keeps its own SSH protocol. This channel
//! only coordinates capacity with direct jobs on the *same* pinned worker.
use super::{Database, Destination, OptionalExtension, hash, transfer};
use devcoordinator2_worker::{
    Request, TicketGrant, TicketKey, TicketStep, TransportClaim, fresh_id,
};
use std::io;

#[derive(Clone)]
pub(crate) struct Target {
    dest: Destination,
    origin: String,
    verified_return: bool,
}

impl Target {
    pub(crate) fn resolve(
        db: &Database,
        name: &str,
        uid: u32,
        verified_return: bool,
    ) -> Option<Self> {
        if name == "local" || !super::safe_name(name) {
            return None;
        }
        db.read(|c| {
            Ok(c.query_row(
                "SELECT h.target,h.windows,h.worker_id,l.worker_id
                 FROM execution_hosts h CROSS JOIN execution_hosts l
                 WHERE h.name=$1 AND h.owner_uid=$2 AND l.name='local' AND h.target<>''
                   AND h.worker_id IS NOT NULL AND l.worker_id IS NOT NULL
                   AND h.worker_id<>l.worker_id AND h.health->'transport_claims'='true'::jsonb
                   AND (NOT $3 OR h.health->'verified_transport_return'='true'::jsonb)",
                crate::database::params![name, uid, verified_return],
                |r| {
                    Ok(Self {
                        dest: Destination {
                            target: r.get(0)?,
                            uid,
                            windows: r.get(1)?,
                            worker_id: Some(r.get(2)?),
                        },
                        origin: r.get(3)?,
                        verified_return,
                    })
                },
            )
            .optional()?)
        })
        .ok()?
    }

    pub(crate) fn digest(&self) -> String {
        hash(
            &serde_json::to_vec(&(
                &self.origin,
                self.dest.uid,
                &self.dest.target,
                self.dest.windows,
                &self.dest.worker_id,
            ))
            .expect("pinned connection"),
        )
    }

    pub(crate) fn ticket(
        self,
        project: &str,
        title: &str,
        demand: devcoordinator2_worker::Demand,
    ) -> io::Result<Ticket> {
        let id = format!("transport-{}", fresh_id()?);
        let grant = if self.verified_return {
            Some(TicketGrant {
                id: id.clone(),
                worker_id: self
                    .dest
                    .worker_id
                    .clone()
                    .ok_or_else(|| io::Error::other("missing worker pin"))?,
                origin: self.origin.clone(),
                controller_key: TicketKey(fresh_id()?),
                wrapper_key: TicketKey(fresh_id()?),
            })
        } else {
            None
        };
        Ok(Ticket {
            grant,
            claim: TransportClaim {
                id,
                origin: self.origin,
                project: project.to_owned(),
                title: title.to_owned(),
                demand,
            },
            dest: self.dest,
        })
    }
}

/// A fresh id is created exactly once at registration. Repeated handshakes
/// never create duplicate reservations or convert another origin's ticket.
#[derive(Clone)]
pub(crate) struct Ticket {
    dest: Destination,
    claim: TransportClaim,
    grant: Option<TicketGrant>,
}

impl Ticket {
    pub(crate) fn id(&self) -> &str {
        &self.claim.id
    }

    pub(crate) fn grant(&self) -> Option<&TicketGrant> {
        self.grant.as_ref()
    }

    fn authenticated(&self, step: TicketStep) -> Option<Request> {
        self.grant.as_ref().map(|grant| Request::Ticket {
            id: grant.id.clone(),
            worker_id: grant.worker_id.clone(),
            origin: grant.origin.clone(),
            key: grant.controller_key.clone(),
            step,
        })
    }

    pub(crate) async fn ready(&self) -> io::Result<bool> {
        let request = match &self.grant {
            Some(grant) => Request::ReserveTicket {
                claim: self.claim.clone(),
                worker_id: grant.worker_id.clone(),
                controller_sha256: grant.controller_key.verifier(),
                wrapper_sha256: grant.wrapper_key.verifier(),
            },
            None => Request::Transport {
                claim: self.claim.clone(),
            },
        };
        let reply = transfer::transport_call(&self.dest, request).await?;
        match reply.phase.as_str() {
            "waiting" => Ok(false),
            "reserved" => Ok(true),
            _ => Err(io::Error::other("unexpected destination reservation")),
        }
    }

    pub(crate) async fn activate(&self) -> io::Result<()> {
        let request = self.authenticated(TicketStep::Activate).unwrap_or_else(|| {
            Request::ActivateTransport {
                id: self.claim.id.clone(),
                origin: self.claim.origin.clone(),
            }
        });
        let reply = transfer::transport_call(&self.dest, request).await?;
        if reply.phase != "running" {
            return Err(io::Error::other("destination claim unavailable"));
        }
        Ok(())
    }

    pub(crate) async fn cancel_unstarted(&self) -> io::Result<()> {
        if let Some(request) = self.authenticated(TicketStep::CancelUnstarted) {
            let reply = transfer::transport_call(&self.dest, request).await?;
            if reply.phase != "cancelled" {
                return Err(io::Error::other("destination cancellation unconfirmed"));
            }
            return Ok(());
        }
        self.release().await
    }

    pub(crate) async fn release(&self) -> io::Result<()> {
        let request =
            self.authenticated(TicketStep::Release)
                .unwrap_or_else(|| Request::ReleaseTransport {
                    id: self.claim.id.clone(),
                    origin: self.claim.origin.clone(),
                });
        let reply = transfer::transport_call(&self.dest, request).await?;
        if reply.phase != "released" {
            return Err(io::Error::other("destination release unconfirmed"));
        }
        Ok(())
    }
}
