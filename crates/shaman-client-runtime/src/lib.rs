//! What a Client runs on besides its own drawing (ADR-0084): it reads a
//! Server's streams, carries out what a Client's model asks of a Server,
//! recovers, and keeps the timers that wake a Client. It stands over the
//! model (`shaman-client-model`) and the managed Client
//! (`shaman-managed-client`), and names tokio, and no terminal and no Rune.
//!
//! It drives a model it does not hold, since the desktop app's toolkit
//! keeps its state on a thread of its own. [`Runtime::next`] hands its Client
//! each [`Event`] with a [`Ticket`]; the Client applies it to its model where
//! the model lives and hands back a [`Reply`] naming that ticket, which
//! [`Runtime::carry_out`] carries out, as it does a reply to what the reader
//! did. A Client whose model lives on another thread is driven by
//! [`Runtime::run`], its replies coming back through a [`Replier`] on one
//! route in the order its model made them, and its model refusing an answer
//! the runtime judged still awaited before a reply it has made since, which
//! the runtime judges afresh as it hands it out again; the
//! TUI, whose model is beside its loop and so never moves on unseen, calls
//! the two in that loop between reading its terminal and drawing, and says
//! what it wants kept ([`Wants`]) on the reply it makes once it has drawn.
//!
//! A Client driven by [`Runtime::run`] owes it what its docs list, and
//! nothing here checks: every reply through its one [`Replier`], each act
//! of the reader's replied to as it is applied and before its model takes
//! anything else; each handed event taken through [`Replier::take`]; the
//! asks each of its model's outcomes owes, which [`owed`] states once; and
//! what it wants kept on the reply that answers an event.
//!
//! A Client supplies what only its platform can do ([`Client`]): reading the
//! clipboard, opening a link, turning an image's bytes into something it can
//! draw, and carrying out its own requests. Being handed an event is what
//! wakes a Client to draw. What the runtime hands a Client of an image is
//! its bytes, which the Client turns into what it draws.
//!
//! What is carried out here is in three kinds of [`Ask`]: what the model's
//! entrance asks ([`Ask::Model`]); what the runtime carries out of its own
//! for every Client — a Session's streams and attach, the listings,
//! Workspaces, Skills, Attachments, a Session's context and a Server's
//! metrics ([`RuntimeRequest`]); and a Client's own requests, of the surfaces
//! that have not moved to the model yet, which travel through the runtime as
//! [`Ask::Own`] and are carried out by the Client with what the runtime
//! reaches. As a surface moves to the model, its requests move into
//! [`RuntimeRequest`] or the model's transitions, and its answers into
//! [`RuntimeEvent`], and the shape of the interface stays as it is.

pub mod access;
mod asks;
mod attach;
mod client;
mod events;
mod interactive;
pub mod owed;
mod refusals;
pub mod relays;
mod runtime;
mod spawn;
pub mod taking;
mod tasks;
mod timers;

pub use asks::{Ask, Replier, Replies, Reply, RuntimeRequest, Ticket, Wants, Whereabouts, replies};
pub use client::{Client, OwnRequestContext};
pub use events::{Event, Handed, RuntimeEvent};
pub use refusals::Refusals;
pub use runtime::{ApplySpawn, Runtime, RuntimeTimings};
