//! `AuthoritativeServer` record and impl.
//!
//! Split out of `authority.rs` in round 107; same code, own module.

use super::*;

/// The authoritative game server core: owns the world, sessions, tick and ids.
///
/// See the module documentation for the protocol rules the server enforces.
#[derive(Debug)]
pub struct AuthoritativeServer {
    pub(super) config: ServerConfig,
    pub(super) world: World,
    pub(super) tick: u64,
    pub(super) next_client_id: u64,
    pub(super) next_session: u64,
    pub(super) next_snapshot_seq: u64,
    pub(super) sessions: BTreeMap<ClientId, Session>,
}

impl AuthoritativeServer {
    /// Build a server with an empty default [`World`].
    ///
    /// Starts at the world's tick (zero for a fresh world).
    pub fn new(config: ServerConfig) -> Result<Self, ConfigError> {
        Self::with_world(config, World::default())
    }

    /// Build a server around a caller-provided world (for scenes with statics).
    ///
    /// The starting authority tick is `world.ticks()`. The server takes
    /// ownership of the world and never hands out mutable access.
    pub fn with_world(config: ServerConfig, world: World) -> Result<Self, ConfigError> {
        config.validate()?;
        let tick = world.ticks();
        Ok(Self {
            config,
            world,
            tick,
            next_client_id: 1,
            next_session: 1,
            next_snapshot_seq: 1,
            sessions: BTreeMap::new(),
        })
    }

    /// The configuration in force.
    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    /// Current authority tick; equal to the owned world's tick.
    pub fn current_tick(&self) -> u64 {
        self.tick
    }

    /// Read-only view of the authoritative world (for inspection and tests).
    pub fn world(&self) -> &World {
        &self.world
    }

    /// Number of currently connected sessions.
    pub fn client_count(&self) -> usize {
        self.sessions.len()
    }

    /// Connected client ids in ascending order (the deterministic tick order).
    pub fn clients(&self) -> impl Iterator<Item = ClientId> + '_ {
        self.sessions.keys().copied()
    }

    /// World body id of a connected client.
    pub fn body_of(&self, client: ClientId) -> Option<u64> {
        self.sessions.get(&client).map(|session| session.body)
    }

    /// Display name a client joined with, if it is connected.
    pub fn player_name(&self, client: ClientId) -> Option<&str> {
        self.sessions
            .get(&client)
            .map(|session| session.name.as_str())
    }

    /// Highest input sequence applied for a connected client (`0` if none).
    pub fn last_processed_seq(&self, client: ClientId) -> Option<u64> {
        self.sessions
            .get(&client)
            .map(|session| session.last_processed_seq)
    }

    /// Highest snapshot tick acknowledged by a connected client.
    pub fn acked_tick(&self, client: ClientId) -> Option<u64> {
        self.sessions
            .get(&client)
            .and_then(|session| session.acked_tick)
    }

    /// Validate a state-free greeting.
    ///
    /// `Hello` has no authority effect; only the name bound is checked.
    pub fn hello(&self, hello: &Hello) -> Result<(), ServerError> {
        if hello.name.len() > MAX_NAME_BYTES {
            return Err(ServerError::NameTooLong {
                len: hello.name.len(),
                limit: MAX_NAME_BYTES,
            });
        }
        Ok(())
    }

    /// Join: allocate a never-reused client id and session token and spawn a
    /// real player body at a server-chosen position.
    ///
    /// `request.client` must be [`ClientId::NONE`]; the server owns the id
    /// space. A non-zero claim is rejected: an already-issued id (active or
    /// retired) as [`ServerError::DuplicateClientId`], any other as
    /// [`ServerError::ClientIdNotServerAssigned`]. A full server rejects with
    /// [`ServerError::ServerFull`]. Failed joins consume no id, token or body.
    pub fn join(&mut self, request: Join) -> Result<Welcome, ServerError> {
        if request.client != ClientId::NONE {
            if request.client.get() < self.next_client_id {
                return Err(ServerError::DuplicateClientId(request.client));
            }
            return Err(ServerError::ClientIdNotServerAssigned(request.client));
        }
        if request.name.len() > MAX_NAME_BYTES {
            return Err(ServerError::NameTooLong {
                len: request.name.len(),
                limit: MAX_NAME_BYTES,
            });
        }
        if self.sessions.len() >= self.config.max_clients {
            return Err(ServerError::ServerFull);
        }
        let next_client_id = self.next_client_id;
        let Some(following_client_id) = next_client_id.checked_add(1) else {
            return Err(ServerError::ClientIdsExhausted);
        };
        let session_token = self.next_session;
        let Some(following_session) = session_token.checked_add(1) else {
            return Err(ServerError::SessionTokensExhausted);
        };
        let client = ClientId::new(next_client_id);
        let session = SessionToken::new(session_token);
        let body = self.spawn_player(client);
        self.next_client_id = following_client_id;
        self.next_session = following_session;
        self.sessions.insert(
            client,
            Session {
                token: session,
                body,
                name: request.name,
                pending: VecDeque::new(),
                last_accepted_seq: 0,
                last_processed_seq: 0,
                highest_snapshot_tick: None,
                acked_tick: None,
            },
        );
        Ok(Welcome {
            client,
            body,
            session,
            tick: self.tick,
        })
    }

    pub(super) fn spawn_player(&mut self, client: ClientId) -> u64 {
        let config = &self.config;
        let slot = i128::from(client.get().saturating_sub(1));
        let offset = slot.saturating_mul(i128::from(config.spawn_spacing_mm));
        let x = i128::from(config.spawn_center_mm[0])
            .saturating_add(offset)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        let center = [x, config.spawn_center_mm[1], config.spawn_center_mm[2]];
        let half = config.player_half_mm;
        let aabb = Aabb::new(
            [
                center[0].saturating_sub(half[0]),
                center[1].saturating_sub(half[1]),
                center[2].saturating_sub(half[2]),
            ],
            [
                center[0].saturating_add(half[0]),
                center[1].saturating_add(half[1]),
                center[2].saturating_add(half[2]),
            ],
        );
        self.world
            .spawn(config.zone.get(), aabb, [0, 0, 0], config.player_mass)
    }

    /// Submit a client command after validating client, session and sequence.
    ///
    /// Validation order: client exists, session matches, `seq` is strictly above
    /// the last accepted sequence and within `seq_window`, then action and queue
    /// capacity. Velocity components are clamped to `[-max_speed_mm_s,
    /// max_speed_mm_s]` and acceptance reports `clamped: true` instead of
    /// silently widening authority. A full queue rejects with
    /// [`ServerError::QueueFull`] and does not consume the sequence, so the same
    /// `seq` may be retried once space is available.
    ///
    /// [`Action::Disconnect`] validates the same way and then removes the
    /// session and despawns the body; its velocity is not queued.
    pub fn submit_command(&mut self, input: Input) -> Result<SubmitOutcome, ServerError> {
        let client = input.client;
        let Some(session) = self.sessions.get(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        if session.token != input.session {
            return Err(ServerError::BadSession { client });
        }
        let last_accepted = session.last_accepted_seq;
        if input.seq <= last_accepted {
            return Err(ServerError::StaleSequence {
                client,
                seq: input.seq,
                last_accepted,
            });
        }
        let window = self.config.seq_window;
        if input.seq - last_accepted > window {
            return Err(ServerError::SequenceTooFarAhead {
                client,
                seq: input.seq,
                last_accepted,
                window,
            });
        }
        if input.action == Action::Disconnect {
            let info = self.leave(client, input.session)?;
            return Ok(SubmitOutcome::Disconnected {
                body: info.body,
                despawned: info.despawned,
            });
        }
        let max_speed = self.config.max_speed_mm_s;
        let clamped_velocity = [
            input.velocity_mm_s[0].clamp(-max_speed, max_speed),
            input.velocity_mm_s[1].clamp(-max_speed, max_speed),
            input.velocity_mm_s[2].clamp(-max_speed, max_speed),
        ];
        let clamped = clamped_velocity != input.velocity_mm_s;
        let Some(session) = self.sessions.get_mut(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        if session.pending.len() >= self.config.max_pending_per_client {
            return Err(ServerError::QueueFull { client });
        }
        session.pending.push_back(PendingCommand {
            seq: input.seq,
            velocity_mm_s: clamped_velocity,
            clamped,
        });
        session.last_accepted_seq = input.seq;
        Ok(SubmitOutcome::Queued {
            seq: input.seq,
            velocity_mm_s: clamped_velocity,
            clamped,
        })
    }

    /// Advance the authority by one fixed step.
    ///
    /// For each session the newest pending command is taken (older pending
    /// commands are superseded), commands are applied in ascending client id
    /// order up to `max_commands_per_tick`, each applied command calls
    /// [`World::set_velocity`] and records its `processed_seq`, every remaining
    /// session gets the idle policy, and finally [`World::tick`] runs once with
    /// `dt_ns`. The authority tick advances by exactly one and is never supplied
    /// by a client.
    pub fn tick(&mut self) -> Result<TickReport, ServerError> {
        let next_tick = self.tick.checked_add(1).ok_or(ServerError::TickOverflow)?;
        let zone = self.config.zone.get();

        // `latest` ends up in ascending ClientId order because `sessions` is a
        // BTreeMap keyed by ClientId.
        let mut latest: Vec<(ClientId, PendingCommand)> = Vec::new();
        let mut superseded = 0usize;
        for (client, session) in self.sessions.iter_mut() {
            if let Some(command) = session.pending.pop_back() {
                superseded += session.pending.len();
                session.pending.clear();
                latest.push((*client, command));
            }
        }

        let mut acks: Vec<CommandAck> = Vec::new();
        let mut applied: BTreeSet<ClientId> = BTreeSet::new();
        let mut dropped = 0usize;
        for (client, command) in latest {
            if acks.len() >= self.config.max_commands_per_tick {
                dropped += 1;
                continue;
            }
            let Some(session) = self.sessions.get(&client) else {
                dropped += 1;
                continue;
            };
            let body = session.body;
            let token = session.token;
            if self.world.set_velocity(zone, body, command.velocity_mm_s) {
                if let Some(session) = self.sessions.get_mut(&client) {
                    session.last_processed_seq = command.seq;
                }
                applied.insert(client);
                acks.push(CommandAck {
                    client,
                    session: token,
                    tick: next_tick,
                    processed_seq: command.seq,
                    velocity_mm_s: command.velocity_mm_s,
                    clamped: command.clamped,
                });
            } else {
                // Defensive: an active session's body should always exist.
                dropped += 1;
            }
        }

        if self.config.idle_policy == IdlePolicy::Zero {
            for (client, session) in &self.sessions {
                if !applied.contains(client) {
                    self.world.set_velocity(zone, session.body, [0, 0, 0]);
                }
            }
        }

        let stats = self.world.tick(self.config.dt_ns);
        debug_assert_eq!(self.world.ticks(), next_tick);
        self.tick = next_tick;
        Ok(TickReport {
            tick: next_tick,
            acks,
            dropped_commands: dropped,
            superseded_commands: superseded,
            stats,
        })
    }

    /// Build a full snapshot for `client`, read from the live world bodies.
    ///
    /// The snapshot gets the next global `snapshot_seq` and the current tick,
    /// lists every connected player in ascending client id order with the
    /// body's actual centre and velocity after the latest tick, and records the
    /// tick as the highest tick for which this client may send an [`Ack`].
    /// The size is checked against `max_snapshot_bytes` before allocating the
    /// player list or consuming a sequence number.
    pub fn snapshot_for(&mut self, client: ClientId) -> Result<Snapshot, ServerError> {
        let Some(session) = self.sessions.get(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        let token = session.token;
        let player_count = self.sessions.len();
        let frame_len = snapshot_frame_len(player_count);
        if frame_len > self.config.max_snapshot_bytes {
            return Err(ServerError::SnapshotTooLarge {
                encoded: frame_len,
                limit: self.config.max_snapshot_bytes,
            });
        }
        let next_seq = self.next_snapshot_seq;
        let Some(following_seq) = next_seq.checked_add(1) else {
            return Err(ServerError::SnapshotSeqExhausted);
        };
        let zone = self.world.zone(self.config.zone.get());
        let mut players = Vec::with_capacity(player_count);
        for (player_client, player_session) in &self.sessions {
            let Some(body) = zone.and_then(|zone| zone.body(player_session.body)) else {
                return Err(ServerError::WorldDesync {
                    client: *player_client,
                    body: player_session.body,
                });
            };
            players.push(PlayerSnapshot {
                client: *player_client,
                body: body.id,
                center_mm: body.center_mm,
                velocity_mm_s: body.velocity_mm_s,
                last_seq: player_session.last_processed_seq,
                connected: true,
            });
        }
        let tick = self.tick;
        self.next_snapshot_seq = following_seq;
        if let Some(session) = self.sessions.get_mut(&client) {
            session.highest_snapshot_tick = Some(tick);
        }
        Ok(Snapshot {
            client,
            session: token,
            tick,
            snapshot_seq: next_seq,
            players,
        })
    }

    /// Build one full snapshot per connected client, in ascending client id
    /// order. Each snapshot has its own `snapshot_seq` and recipient session.
    pub fn snapshots(&mut self) -> Result<Vec<(ClientId, Snapshot)>, ServerError> {
        let clients: Vec<ClientId> = self.sessions.keys().copied().collect();
        let mut out = Vec::with_capacity(clients.len());
        for client in clients {
            out.push((client, self.snapshot_for(client)?));
        }
        Ok(out)
    }

    /// Apply a client's acknowledgement of a snapshot tick.
    ///
    /// The tick must not be lower than the highest tick already acked, and must
    /// not be higher than the newest tick for which a snapshot was built for
    /// this client (nor higher than the authority tick). Re-acking the same
    /// tick succeeds without changing state. Only the highest acked tick is
    /// stored per session, so ack tracking is bounded by `max_clients`.
    pub fn ack_snapshot(&mut self, ack: Ack) -> Result<(), ServerError> {
        let current_tick = self.tick;
        let client = ack.client;
        let Some(session) = self.sessions.get_mut(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        if session.token != ack.session {
            return Err(ServerError::BadSession { client });
        }
        if let Some(last_acked) = session.acked_tick {
            if ack.tick < last_acked {
                return Err(ServerError::AckRegressed {
                    client,
                    tick: ack.tick,
                    last_acked,
                });
            }
        }
        let Some(sent_tick) = session.highest_snapshot_tick else {
            return Err(ServerError::NoSnapshotSent {
                client,
                tick: ack.tick,
            });
        };
        let max_allowed = sent_tick.min(current_tick);
        if ack.tick > max_allowed {
            return Err(ServerError::AckFuture {
                client,
                tick: ack.tick,
                max_allowed,
            });
        }
        session.acked_tick = Some(
            session
                .acked_tick
                .map_or(ack.tick, |last_acked| last_acked.max(ack.tick)),
        );
        Ok(())
    }

    /// Remove a session and despawn its body through [`World::despawn`].
    ///
    /// Pending commands are discarded with the session. Wrong session tokens
    /// and unknown or already-left clients are rejected without changing state.
    pub fn leave(
        &mut self,
        client: ClientId,
        session: SessionToken,
    ) -> Result<LeaveInfo, ServerError> {
        let Some(existing) = self.sessions.get(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        if existing.token != session {
            return Err(ServerError::BadSession { client });
        }
        let Some(removed) = self.sessions.remove(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        let despawned = self.world.despawn(self.config.zone.get(), removed.body);
        Ok(LeaveInfo {
            client,
            body: removed.body,
            despawned,
        })
    }

    /// Handle one decoded client message and return the replies to send, in
    /// order.
    ///
    /// * `Hello` is validated and ignored (no reply on success).
    /// * `Join` success returns `Welcome` followed immediately by a full
    ///   `Snapshot`, so a fresh or reconnected client is restored from complete
    ///   state without any delta history.
    /// * `Input` and `Ack` succeed silently; the tick report and snapshots carry
    ///   the results. `Input` with [`Action::Disconnect`] and `Leave` remove the
    ///   session silently.
    /// * Any refusal returns a single [`Message::Reject`] with the mapped
    ///   [`RejectCode`] and a static detail string.
    /// * Server-to-client message types sent to the server are refused as
    ///   `UnexpectedMessage`.
    pub fn handle_message(&mut self, message: Message) -> Vec<Message> {
        match message {
            Message::Hello(hello) => match self.hello(&hello) {
                Ok(()) => Vec::new(),
                Err(error) => vec![Message::Reject(reject_for(
                    &error,
                    ClientId::NONE,
                    SessionToken::NONE,
                ))],
            },
            Message::Join(join) => {
                let claimed = join.client;
                match self.join(join) {
                    Ok(welcome) => {
                        let client = welcome.client;
                        let session = welcome.session;
                        match self.snapshot_for(client) {
                            Ok(snapshot) => {
                                vec![Message::Welcome(welcome), Message::Snapshot(snapshot)]
                            }
                            Err(error) => {
                                // Defensive rollback; validated configs cannot
                                // reach this path in normal operation.
                                let _ = self.leave(client, session);
                                vec![Message::Reject(reject_for(&error, client, session))]
                            }
                        }
                    }
                    Err(error) => vec![Message::Reject(reject_for(
                        &error,
                        claimed,
                        SessionToken::NONE,
                    ))],
                }
            }
            Message::Input(input) => {
                let (client, session) = (input.client, input.session);
                match self.submit_command(input) {
                    Ok(_) => Vec::new(),
                    Err(error) => vec![Message::Reject(reject_for(&error, client, session))],
                }
            }
            Message::Ack(ack) => {
                let (client, session) = (ack.client, ack.session);
                match self.ack_snapshot(ack) {
                    Ok(()) => Vec::new(),
                    Err(error) => vec![Message::Reject(reject_for(&error, client, session))],
                }
            }
            Message::Leave(leave) => {
                let (client, session) = (leave.client, leave.session);
                match self.leave(client, session) {
                    Ok(_) => Vec::new(),
                    Err(error) => vec![Message::Reject(reject_for(&error, client, session))],
                }
            }
            other => {
                let (client, session) = message_identity(&other);
                vec![Message::Reject(Reject {
                    code: RejectCode::UnexpectedMessage,
                    client,
                    session,
                    detail: RejectCode::UnexpectedMessage.message().to_owned(),
                })]
            }
        }
    }
}
