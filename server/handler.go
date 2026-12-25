package main

import (
	"encoding/json"
	"log"
	"net"
	"net/http"
	"time"

	"github.com/gorilla/websocket"
)

// SignalMessage is the envelope for all signaling messages.
type SignalMessage struct {
	Type            string          `json:"type"`
	Role            string          `json:"role,omitempty"`
	Payload         json.RawMessage `json:"payload,omitempty"`
	Message         string          `json:"message,omitempty"`
	Code            string          `json:"code,omitempty"`
	PeerInfo        *PeerInfo       `json:"peer_info,omitempty"`
	ProtocolVersion string          `json:"protocol_version,omitempty"`
}

const signalingProtocolVersion = "3.0.0"

const (
	writeTimeout         = 10 * time.Second
	maxRegistrationBytes = 64 * 1024
	// One relay frame: the client's MAX_FRAME_BYTES (4 MiB) plus its 4-byte
	// length prefix. Messages are buffered whole, so this bounds per-peer memory.
	maxRelayFrameBytes = 4*1024*1024 + 4
)

var registrationReadTimeout = 10 * time.Second

// PeerInfo carries network information about a peer.
type PeerInfo struct {
	PublicIP   string `json:"public_ip"`
	PublicPort int    `json:"public_port"`
	LocalIP    string `json:"local_ip,omitempty"`
	LocalPort  int    `json:"local_port,omitempty"`
}

var upgrader = websocket.Upgrader{
	ReadBufferSize:  256 * 1024,
	WriteBufferSize: 256 * 1024,
	CheckOrigin:     func(r *http.Request) bool { return true },
}

// WebSocketHandler handles the /ws/{code} endpoint.
func (s *Server) WebSocketHandler(w http.ResponseWriter, r *http.Request) {
	// Empty code: the /ws route, where a sender asks for a fresh nameplate.
	code := r.PathValue("code")
	allocate := code == ""

	conn, err := upgrader.Upgrade(w, r, nil)
	if err != nil {
		log.Printf("upgrade error: %v", err)
		return
	}

	// Bound the initial unauthenticated registration message and connection time.
	conn.SetReadLimit(maxRegistrationBytes)
	_ = conn.SetReadDeadline(time.Now().Add(registrationReadTimeout))
	var reg SignalMessage
	if err := conn.ReadJSON(&reg); err != nil {
		log.Printf("read register error: %v", err)
		conn.Close()
		return
	}

	if reg.Type != "register" || (reg.Role != "sender" && reg.Role != "receiver") {
		sendErrorConn(conn, "INVALID_MESSAGE", "first message must be register with role sender or receiver")
		conn.Close()
		return
	}

	peer := &Peer{
		Conn: conn,
		Role: reg.Role,
		Info: reg.PeerInfo,
		Done: make(chan struct{}),

		Forwarded: s.forwardedInfo(r),
	}

	var sess *Session
	if allocate {
		if peer.Role != "sender" {
			sendErrorConn(conn, "INVALID_MESSAGE", "only a sender can request a nameplate; receivers join /ws/{nameplate}")
			conn.Close()
			return
		}
		code, sess, err = s.AllocatePeer(peer)
		if err != nil {
			sendErrorConn(conn, "NO_CAPACITY", err.Error())
			conn.Close()
			return
		}
		if err := peer.WriteJSON(SignalMessage{
			Type:            "allocated",
			Code:            code,
			ProtocolVersion: signalingProtocolVersion,
		}); err != nil {
			log.Printf("allocated write error on session %s: %v", code, err)
			s.RemoveSession(code, sess)
			conn.Close()
			return
		}
	} else {
		sess, err = s.RegisterPeer(code, peer)
		if err != nil {
			sendErrorConn(conn, "CODE_IN_USE", err.Error())
			conn.Close()
			return
		}
	}
	_ = conn.SetReadDeadline(time.Time{})
	conn.SetReadLimit(maxRelayFrameBytes)
	sess.mu.Lock()
	bothConnected := sess.BothConnected() && !sess.peersNotified
	if bothConnected {
		sess.peersNotified = true
	}
	sess.mu.Unlock()

	// If both peers are now connected, notify each.
	if bothConnected {
		s.notifyPeersJoined(sess)
	}

	// Message forwarding loop.
	s.forwardLoop(sess, peer, code)

	// After forwardLoop exits, check if this peer should run the relay.
	// Only the sender's goroutine runs the relay to avoid races.
	sess.mu.Lock()
	shouldRelay := sess.RelayActive && peer.Role == "sender"
	shouldWait := sess.RelayActive && peer.Role == "receiver"
	sess.mu.Unlock()

	if shouldRelay {
		// Wait for the receiver's forwardLoop to exit.
		sess.mu.Lock()
		receiver := sess.Receiver
		sess.mu.Unlock()
		if receiver != nil {
			<-receiver.Done
		}

		sess.mu.Lock()
		sender := sess.Sender
		receiver = sess.Receiver
		sess.mu.Unlock()

		if sender != nil && receiver != nil {
			// Set larger read limits for binary relay traffic.
			sender.Conn.SetReadLimit(maxRelayFrameBytes)
			receiver.Conn.SetReadLimit(maxRelayFrameBytes)

			relayLoop(sender, receiver, s.relayLimiter)

			sender.Close()
			receiver.Close()
		}

		sess.mu.Lock()
		sess.Sender = nil
		sess.Receiver = nil
		sess.mu.Unlock()
		s.RemoveSession(code, sess)

		// Signal that relay is done so the receiver's handler can exit.
		sess.signalRelayDone()
	} else if shouldWait {
		// The receiver's HTTP handler must stay alive while the relay runs,
		// otherwise the HTTP server closes the underlying TCP connection.
		<-sess.relayDone
	}
}

func (s *Server) notifyPeersJoined(sess *Session) {
	sess.mu.Lock()
	sender := sess.Sender
	receiver := sess.Receiver
	sess.mu.Unlock()

	if sender == nil || receiver == nil {
		return
	}

	senderInfo := buildPeerInfo(sender)
	receiverInfo := buildPeerInfo(receiver)

	// Tell the sender about the receiver.
	_ = sender.WriteJSON(SignalMessage{
		Type:            "peer_joined",
		PeerInfo:        receiverInfo,
		ProtocolVersion: signalingProtocolVersion,
	})

	// Tell the receiver about the sender.
	_ = receiver.WriteJSON(SignalMessage{
		Type:            "peer_joined",
		PeerInfo:        senderInfo,
		ProtocolVersion: signalingProtocolVersion,
	})
}

// buildPeerInfo merges the peer's registered info (local_ip, local_port)
// with the detected public IP from the WebSocket connection.
func buildPeerInfo(p *Peer) *PeerInfo {
	if p.Forwarded != nil {
		return forwardedPeerInfo(p)
	}
	detected := peerInfoFromConn(p.Conn)

	if p.Info == nil {
		return detected
	}

	// Use detected public IP, but keep the registered local info
	return &PeerInfo{
		PublicIP:   detected.PublicIP,
		PublicPort: p.Info.LocalPort, // QUIC port, not WebSocket port
		LocalIP:    p.Info.LocalIP,
		LocalPort:  p.Info.LocalPort,
	}
}

// pauseForTest lets a test stop inside the locked sections that decide about
// the relay. It does nothing in the running server.
func (s *Server) pauseForTest(where string) {
	if s.testPause != nil {
		s.testPause(where)
	}
}

func (s *Server) forwardLoop(sess *Session, peer *Peer, code string) {
	defer func() {
		// Signal that this peer's forwardLoop has exited.
		peer.signalDone()

		// Look and leave in one locked section. A relay request takes the same
		// lock, so it either sees this peer gone, or is seen here.
		sess.mu.Lock()
		if sess.RelayActive {
			// The relay takes ownership of the connections and the session.
			sess.mu.Unlock()
			return
		}
		other := sess.OtherPeer(peer)
		// Did the peer that stays behind ask for the relay? Released clients
		// wait for it and ignore peer_disconnected, so they need an error.
		otherWantsRelay := other != nil &&
			((other.Role == "sender" && sess.SenderWantsRelay) ||
				(other.Role == "receiver" && sess.ReceiverWantsRelay))
		s.pauseForTest("leave")
		// No request outlives this: one goes with the peer that made it, the
		// other gets its final error below.
		sess.SenderWantsRelay = false
		sess.ReceiverWantsRelay = false
		if peer.Role == "sender" {
			sess.Sender = nil
		} else {
			sess.Receiver = nil
		}
		empty := sess.Sender == nil && sess.Receiver == nil
		sess.mu.Unlock()

		peer.Close()

		// Notify the other peer about the disconnect.
		if other != nil {
			_ = other.WriteJSON(SignalMessage{
				Type:            "peer_disconnected",
				Message:         peer.Role + " disconnected",
				ProtocolVersion: signalingProtocolVersion,
			})
			if otherWantsRelay {
				// Released clients ignore peer_disconnected while they wait
				// for the relay, and treat an error as final.
				sendError(other, "PEER_LEFT", peer.Role+" left before the relay started")
			}
		}

		if empty {
			s.RemoveSession(code, sess)
		}
	}()

	for {
		var msg SignalMessage
		if err := peer.Conn.ReadJSON(&msg); err != nil {
			if websocket.IsUnexpectedCloseError(err, websocket.CloseNormalClosure, websocket.CloseGoingAway) {
				log.Printf("read error on session %s: %v", code, err)
			}
			return
		}

		switch msg.Type {
		case "disconnect":
			return

		case "relay_ready":
			// Client has acknowledged relay_active and is ready for binary.
			// Exit the forwardLoop so the relay can take over this connection.
			return

		case "spake2", "cert_fingerprint":
			if msg.ProtocolVersion == "" {
				msg.ProtocolVersion = signalingProtocolVersion
			}
			sess.mu.Lock()
			other := sess.OtherPeer(peer)
			sess.mu.Unlock()
			if other != nil {
				if err := other.WriteJSON(msg); err != nil {
					log.Printf("forward error on session %s: %v", code, err)
					return
				}
			}

		case "relay_request":
			if msg.ProtocolVersion == "" {
				msg.ProtocolVersion = signalingProtocolVersion
			}
			// Decide in one locked section, so that a peer who is leaving
			// cannot be counted as one who wants the relay.
			sess.mu.Lock()
			other := sess.OtherPeer(peer)
			if other == nil {
				// Nobody is there to opt in: say so instead of letting the
				// requester wait for a relay that cannot start. The request
				// is over and leaves no flag behind, or a peer who joins
				// later could start the relay with it.
				sess.mu.Unlock()
				sendError(peer, "NO_PEER", "the other side is not connected, so there is no relay to start")
				continue
			}
			if peer.Role == "sender" {
				sess.SenderWantsRelay = true
			} else {
				sess.ReceiverWantsRelay = true
			}
			bothWant := sess.SenderWantsRelay && sess.ReceiverWantsRelay
			s.pauseForTest("request")
			if bothWant {
				sess.RelayActive = true
			}
			sender, receiver := sess.Sender, sess.Receiver
			sess.mu.Unlock()

			if bothWant {
				log.Printf("relay: both peers requested relay for session %s", code)

				if sender != nil {
					_ = sender.WriteJSON(SignalMessage{
						Type:            "relay_active",
						ProtocolVersion: signalingProtocolVersion,
					})
				}
				if receiver != nil {
					_ = receiver.WriteJSON(SignalMessage{
						Type:            "relay_active",
						ProtocolVersion: signalingProtocolVersion,
					})
				}

				// This forwardLoop returns immediately. The other peer's
				// forwardLoop will exit when it receives "relay_ready" from
				// its client. The sender's WebSocketHandler starts the relay
				// after both exit.
				return
			}

			// Forward relay_request to the other peer (only the first one).
			_ = other.WriteJSON(msg)

		default:
			sendError(peer, "UNKNOWN_TYPE", "unsupported message type: "+msg.Type)
		}
	}
}

func peerInfoFromConn(conn *websocket.Conn) *PeerInfo {
	addr := conn.RemoteAddr().String()
	host, port, err := net.SplitHostPort(addr)
	if err != nil {
		return &PeerInfo{PublicIP: addr}
	}
	portNum := 0
	if p, err := net.LookupPort("tcp", port); err == nil {
		portNum = p
	}
	return &PeerInfo{
		PublicIP:   host,
		PublicPort: portNum,
	}
}

func sendErrorConn(conn *websocket.Conn, code string, message string) {
	_ = conn.SetWriteDeadline(time.Now().Add(writeTimeout))
	_ = conn.WriteJSON(SignalMessage{
		Type:            "error",
		Code:            code,
		Message:         message,
		ProtocolVersion: signalingProtocolVersion,
	})
}

func sendError(p *Peer, code string, message string) {
	_ = p.WriteJSON(SignalMessage{
		Type:            "error",
		Code:            code,
		Message:         message,
		ProtocolVersion: signalingProtocolVersion,
	})
}
