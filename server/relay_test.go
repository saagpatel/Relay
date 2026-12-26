package main

import (
	"errors"
	"net"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"

	"github.com/gorilla/websocket"
)

func TestRateLimiter(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		// 1 MB/s rate limit
		limiter := NewRateLimiter(1024 * 1024)

		// Small request should complete instantly
		start := time.Now()
		limiter.Wait(1024) // 1KB
		elapsed := time.Since(start)
		if elapsed > 100*time.Millisecond {
			t.Errorf("small request took too long: %v", elapsed)
		}

		// Drain the bucket
		limiter.Wait(2 * 1024 * 1024) // drain the 2MB bucket

		// Next request should be rate-limited
		start = time.Now()
		limiter.Wait(512 * 1024) // 512KB should take ~0.5s at 1MB/s
		elapsed = time.Since(start)
		if elapsed < 200*time.Millisecond {
			t.Errorf("expected rate limiting, but request completed in %v", elapsed)
		}
	})
}

func TestRateLimiterAllowsFrameLargerThanBucket(t *testing.T) {
	limiter := NewRateLimiter(1)
	limiter.tokens = 0
	limiter.refillRate = 1e9
	start := time.Now()
	limiter.Wait(10) // exceeds the two-byte bucket
	if time.Since(start) > time.Second {
		t.Fatal("large frame did not consume tokens in bounded chunks")
	}
}

func TestRelayRequest(t *testing.T) {
	_, ts := newTestServer(t, 100, 10*time.Minute)
	defer ts.Close()

	sender := dialWS(t, ts, "relay-test")
	defer sender.Close()
	receiver := dialWS(t, ts, "relay-test")
	defer receiver.Close()

	register(sender, "sender")
	register(receiver, "receiver")

	// Drain peer_joined
	readMsg(t, sender)
	readMsg(t, receiver)

	// Sender requests relay
	if err := sender.WriteJSON(SignalMessage{Type: "relay_request"}); err != nil {
		t.Fatalf("send relay_request failed: %v", err)
	}

	// Receiver should get the relay_request forwarded
	msg := readMsg(t, receiver)
	if msg.Type != "relay_request" {
		t.Errorf("expected relay_request, got %s", msg.Type)
	}
	if msg.ProtocolVersion != signalingProtocolVersion {
		t.Errorf("expected protocol_version %s, got %s", signalingProtocolVersion, msg.ProtocolVersion)
	}

	// Receiver also requests relay
	if err := receiver.WriteJSON(SignalMessage{Type: "relay_request"}); err != nil {
		t.Fatalf("recv relay_request failed: %v", err)
	}

	// Both should get relay_active
	sMsg := readMsg(t, sender)
	if sMsg.Type != "relay_active" {
		t.Errorf("sender expected relay_active, got %s", sMsg.Type)
	}
	if sMsg.ProtocolVersion != signalingProtocolVersion {
		t.Errorf("sender expected protocol_version %s, got %s", signalingProtocolVersion, sMsg.ProtocolVersion)
	}

	rMsg := readMsg(t, receiver)
	if rMsg.Type != "relay_active" {
		t.Errorf("receiver expected relay_active, got %s", rMsg.Type)
	}
	if rMsg.ProtocolVersion != signalingProtocolVersion {
		t.Errorf("receiver expected protocol_version %s, got %s", signalingProtocolVersion, rMsg.ProtocolVersion)
	}

	// Both send relay_ready to acknowledge
	sender.WriteJSON(SignalMessage{Type: "relay_ready"})
	receiver.WriteJSON(SignalMessage{Type: "relay_ready"})
}

func TestRelayBinaryForwarding(t *testing.T) {
	_, ts := newTestServer(t, 100, 10*time.Minute)
	defer ts.Close()

	sender := dialWS(t, ts, "binary-relay-test")
	defer sender.Close()
	receiver := dialWS(t, ts, "binary-relay-test")
	defer receiver.Close()

	register(sender, "sender")
	register(receiver, "receiver")

	// Drain peer_joined
	readMsg(t, sender)
	readMsg(t, receiver)

	// Both request relay
	sender.WriteJSON(SignalMessage{Type: "relay_request"})
	readMsg(t, receiver) // drain forwarded relay_request

	receiver.WriteJSON(SignalMessage{Type: "relay_request"})
	readMsg(t, sender)   // drain relay_active
	readMsg(t, receiver) // drain relay_active

	// Both acknowledge with relay_ready
	sender.WriteJSON(SignalMessage{Type: "relay_ready"})
	receiver.WriteJSON(SignalMessage{Type: "relay_ready"})

	// Give the server time to start the relay loop
	time.Sleep(100 * time.Millisecond)

	// Now in relay mode — send binary data
	t.Log("sending binary data from sender")
	testData := []byte("hello from sender via relay")
	if err := sender.WriteMessage(websocket.BinaryMessage, testData); err != nil {
		t.Fatalf("send binary failed: %v", err)
	}

	t.Log("reading binary data from receiver")
	// Receiver should get the binary message
	msgType, data, err := receiver.ReadMessage()
	if err != nil {
		t.Fatalf("recv binary failed: %v", err)
	}
	if msgType != websocket.BinaryMessage {
		t.Errorf("expected binary message, got type %d", msgType)
	}
	if string(data) != "hello from sender via relay" {
		t.Errorf("data mismatch: got %q", string(data))
	}

	// Reverse direction: receiver → sender
	testData2 := []byte("hello from receiver via relay")
	if err := receiver.WriteMessage(websocket.BinaryMessage, testData2); err != nil {
		t.Fatalf("send binary (reverse) failed: %v", err)
	}

	msgType2, data2, err := sender.ReadMessage()
	if err != nil {
		t.Fatalf("recv binary (reverse) failed: %v", err)
	}
	if msgType2 != websocket.BinaryMessage {
		t.Errorf("expected binary message, got type %d", msgType2)
	}
	if string(data2) != "hello from receiver via relay" {
		t.Errorf("data mismatch: got %q", string(data2))
	}

	// Ending either peer must close the opposite relay direction too.
	_ = sender.Close()
	_ = receiver.SetReadDeadline(time.Now().Add(time.Second))
	if _, _, err := receiver.ReadMessage(); err == nil {
		t.Fatal("expected receiver direction to stop when sender disconnected")
	}
}

// dialWS for relay tests needs the standard test helper (already defined in handler_test.go)
// These tests use the shared newTestServer/dialWS/register/readMsg helpers.

// Verify we haven't broken the test helper
func TestNewTestServerHasRelay(t *testing.T) {
	srv, ts := newTestServer(t, 100, 10*time.Minute)
	defer ts.Close()

	if srv.relayLimiter == nil {
		t.Fatal("expected relayLimiter to be set")
	}

	// Health check still works
	wsURL := "ws" + strings.TrimPrefix(ts.URL, "http") + "/ws/health-check"
	conn, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("dial failed: %v", err)
	}
	conn.Close()
}

// releasedCopyWaitsForRelay behaves like the released client while it waits
// for the relay: it asks, then reads until "relay_active" or "error" and
// ignores everything else, "peer_disconnected" included. It reports what ended
// the wait: "active", "error", or "hung" if neither came in time.
func releasedCopyWaitsForRelay(t *testing.T, conn *websocket.Conn, within time.Duration) string {
	t.Helper()
	if err := conn.WriteJSON(SignalMessage{Type: "relay_request"}); err != nil {
		t.Fatalf("send relay_request failed: %v", err)
	}
	deadline := time.Now().Add(within)
	for {
		_ = conn.SetReadDeadline(deadline)
		var msg SignalMessage
		if err := conn.ReadJSON(&msg); err != nil {
			return "hung"
		}
		switch msg.Type {
		case "relay_active":
			return "active"
		case "error":
			return "error"
		}
	}
}

// A released client waiting for the relay ignores peer_disconnected, so when
// the other side leaves the server must also send an error, which it treats as
// final. Otherwise it waits out the server's whole session limit.
func TestLeavingEndsTheRelayWaitOfAReleasedClient(t *testing.T) {
	_, ts := newTestServer(t, 100, 10*time.Minute)
	defer ts.Close()

	sender := dialWS(t, ts, "left-during-relay")
	receiver := dialWS(t, ts, "left-during-relay")
	defer receiver.Close()
	register(sender, "sender")
	register(receiver, "receiver")
	readMsg(t, sender)
	readMsg(t, receiver)

	// The sender refuses by leaving, as a strict sender does.
	go func() {
		time.Sleep(200 * time.Millisecond)
		_ = sender.Close()
	}()
	if got := releasedCopyWaitsForRelay(t, receiver, 3*time.Second); got != "error" {
		t.Fatalf("a released client waiting for the relay ended with %q, want \"error\"", got)
	}
}

// A relay request with nobody on the other side cannot ever start: say so.
func TestRelayRequestWithNobodyThereIsAnError(t *testing.T) {
	_, ts := newTestServer(t, 100, 10*time.Minute)
	defer ts.Close()

	sender := dialWS(t, ts, "relay-alone")
	defer sender.Close()
	register(sender, "sender")
	if got := releasedCopyWaitsForRelay(t, sender, 3*time.Second); got != "error" {
		t.Fatalf("a relay request with no peer ended with %q, want \"error\"", got)
	}
}

// A refused relay request is over. If the peer that made it stays connected and
// the other side joins later, the newcomer's request alone starts nothing: the
// relay needs a fresh request from both.
func TestARefusedRelayRequestDoesNotCountLater(t *testing.T) {
	for _, r := range [][2]string{{"sender", "receiver"}, {"receiver", "sender"}} {
		firstRole, secondRole := r[0], r[1]
		t.Run(firstRole+" asks alone", func(t *testing.T) {
			_, ts := newTestServer(t, 100, 10*time.Minute)
			defer ts.Close()

			first := dialWS(t, ts, "refused-then-joined")
			defer first.Close()
			register(first, firstRole)
			if got := releasedCopyWaitsForRelay(t, first, 3*time.Second); got != "error" {
				t.Fatalf("a relay request with no peer ended with %q, want \"error\"", got)
			}

			second := dialWS(t, ts, "refused-then-joined")
			defer second.Close()
			register(second, secondRole)
			for _, conn := range []*websocket.Conn{first, second} {
				_ = conn.SetReadDeadline(time.Now().Add(3 * time.Second))
				readMsg(t, conn)
			}

			// Forwarded as a request, not answered with a running relay.
			_ = second.WriteJSON(SignalMessage{Type: "relay_request"})
			if msg := readMsg(t, first); msg.Type != "relay_request" {
				t.Fatalf("after a refused request the newcomer's request gave %q, want \"relay_request\"", msg.Type)
			}

			// The fresh request from the first peer is what starts it.
			_ = first.WriteJSON(SignalMessage{Type: "relay_request"})
			for _, conn := range []*websocket.Conn{first, second} {
				if msg := readMsg(t, conn); msg.Type != "relay_active" {
					t.Fatalf("after a request from both got %q, want \"relay_active\"", msg.Type)
				}
			}
		})
	}
}

// A peer that leaves someone who never asked for the relay still gets only the
// plain notice; the error is for those who are waiting on the relay.
func TestLeavingWithoutARelayRequestSendsNoError(t *testing.T) {
	_, ts := newTestServer(t, 100, 10*time.Minute)
	defer ts.Close()

	sender := dialWS(t, ts, "left-plain")
	receiver := dialWS(t, ts, "left-plain")
	defer receiver.Close()
	register(sender, "sender")
	register(receiver, "receiver")
	readMsg(t, sender)
	readMsg(t, receiver)

	_ = sender.Close()
	if msg := readMsg(t, receiver); msg.Type != "peer_disconnected" {
		t.Fatalf("expected peer_disconnected, got %q", msg.Type)
	}
	_ = receiver.SetReadDeadline(time.Now().Add(300 * time.Millisecond))
	var extra SignalMessage
	if err := receiver.ReadJSON(&extra); err == nil {
		t.Fatalf("unexpected extra message %q after peer_disconnected", extra.Type)
	}
}

// One peer leaves in the very moment the other asks for the relay. The server
// is stopped halfway through its decision about the first of the two, the
// second one is sent, and only then does the first go on. Whoever asked must
// always hear how it ended: an error, or a relay whose connection then closes.
func TestLeavingWhileTheOtherAsksForTheRelayNeverHangs(t *testing.T) {
	roles := [][2]string{{"sender", "receiver"}, {"receiver", "sender"}}
	for _, stopIn := range []string{"leave", "request"} {
		for _, r := range roles {
			leaverRole, askerRole := r[0], r[1]
			t.Run(stopIn+" first, "+leaverRole+" leaves", func(t *testing.T) {
				srv, ts := newTestServer(t, 100, 10*time.Minute)
				defer ts.Close()
				reached := make(chan struct{})
				var once sync.Once
				var armed atomic.Bool
				srv.testPause = func(where string) {
					if armed.Load() && where == stopIn {
						once.Do(func() {
							close(reached)
							time.Sleep(200 * time.Millisecond)
						})
					}
				}

				leaver := dialWS(t, ts, "leave-and-ask")
				asker := dialWS(t, ts, "leave-and-ask")
				defer asker.Close()
				register(leaver, leaverRole)
				register(asker, askerRole)
				readMsg(t, leaver)
				readMsg(t, asker)

				if stopIn == "leave" {
					armed.Store(true)
					_ = leaver.Close()
				} else {
					// The leaver wants the relay too, so the asker's request
					// is the one that would start it.
					_ = leaver.WriteJSON(SignalMessage{Type: "relay_request"})
					if msg := readMsg(t, asker); msg.Type != "relay_request" {
						t.Fatalf("expected the forwarded relay_request, got %q", msg.Type)
					}
					armed.Store(true)
					go func() {
						<-reached
						_ = leaver.Close()
					}()
				}
				if stopIn == "leave" {
					<-reached
				}

				switch got := releasedCopyWaitsForRelay(t, asker, 3*time.Second); got {
				case "error":
					// The request came first and found both peers there, so
					// it decides: the leaver must not get in between.
					if stopIn == "request" {
						t.Fatal("the leaving peer got in while the relay was being started")
					}
				case "active":
					_ = asker.WriteJSON(SignalMessage{Type: "relay_ready"})
					_ = asker.SetReadDeadline(time.Now().Add(3 * time.Second))
					_, _, err := asker.ReadMessage()
					var netErr net.Error
					if err == nil || (errors.As(err, &netErr) && netErr.Timeout()) {
						t.Fatalf("the relay started with nobody there and stayed open: %v", err)
					}
				default:
					t.Fatalf("the peer that asked for the relay ended with %q", got)
				}
			})
		}
	}
}
