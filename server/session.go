package main

import (
	"sync"
	"time"

	"github.com/gorilla/websocket"
)

// Session represents a signaling session between two peers.
type Session struct {
	Code               string
	Sender             *Peer
	Receiver           *Peer
	CreatedAt          time.Time
	ExpiresAt          time.Time
	RelayActive        bool
	peersNotified      bool
	SenderWantsRelay   bool
	ReceiverWantsRelay bool
	senderReserved     bool
	receiverReserved   bool
	relayDone          chan struct{} // closed when relay loop finishes
	relayDoneOnce      sync.Once
	mu                 sync.Mutex
}

// Peer represents one side of a signaling session.
type Peer struct {
	Conn      *websocket.Conn
	Role      string
	Info      *PeerInfo // from register message (local_ip, local_port)
	Done      chan struct{}
	writeMu   sync.Mutex
	closeOnce sync.Once
	doneOnce  sync.Once

	// Forwarded is where a trusted proxy says this peer is, else nil.
	Forwarded *PeerInfo
}

// WriteJSON sends a JSON message to the peer, safe for concurrent use.
func (p *Peer) WriteJSON(v interface{}) error {
	p.writeMu.Lock()
	defer p.writeMu.Unlock()
	_ = p.Conn.SetWriteDeadline(time.Now().Add(writeTimeout))
	return p.Conn.WriteJSON(v)
}

// BothConnected returns true when sender and receiver are both present.
func (s *Session) BothConnected() bool {
	return s.Sender != nil && s.Receiver != nil
}

// OtherPeer returns the peer that is not p, or nil.
func (s *Session) OtherPeer(p *Peer) *Peer {
	if p == s.Sender {
		return s.Receiver
	}
	return s.Sender
}

// Close gracefully closes both WebSocket connections and signals done.
func (s *Session) Close() {
	s.mu.Lock()
	defer s.mu.Unlock()

	if s.Sender != nil {
		s.Sender.Close()
		s.Sender = nil
	}
	if s.Receiver != nil {
		s.Receiver.Close()
		s.Receiver = nil
	}
}

func (s *Session) signalRelayDone() {
	s.relayDoneOnce.Do(func() { close(s.relayDone) })
}

// Close gracefully closes the peer's WebSocket connection.
func (p *Peer) Close() {
	p.closeOnce.Do(func() {
		if p.Conn != nil {
			p.writeMu.Lock()
			_ = p.Conn.SetWriteDeadline(time.Now().Add(writeTimeout))
			p.Conn.WriteMessage(
				websocket.CloseMessage,
				websocket.FormatCloseMessage(websocket.CloseNormalClosure, ""),
			)
			p.writeMu.Unlock()
			p.Conn.Close()
		}
	})
	p.signalDone()
}

func (p *Peer) signalDone() {
	p.doneOnce.Do(func() {
		close(p.Done)
	})
}
