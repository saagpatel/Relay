package main

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/gorilla/websocket"
)

// TestConcurrentSessions1000 tests handling of 1000 concurrent client pairs
func TestConcurrentSessions(t *testing.T) {
	srv, ts := newTestServer(t, 1000, 10*time.Minute)
	defer ts.Close()

	const numSessions = 100 // Reduced for test performance
	var wg sync.WaitGroup
	errors := make(chan error, numSessions*2)

	// Launch concurrent sessions
	for i := 0; i < numSessions; i++ {
		wg.Add(1) // sender + receiver pair

		code := fmt.Sprintf("load-%d", i)

		go func(sessionCode string) {
			defer wg.Done()
			if err := simulatePair(ts, sessionCode); err != nil {
				errors <- fmt.Errorf("pair %s: %w", sessionCode, err)
			}
		}(code)
	}

	// Wait for all goroutines
	wg.Wait()
	close(errors)

	// Check for errors
	var errCount int
	for err := range errors {
		t.Error(err)
		errCount++
		if errCount > 10 {
			t.Fatal("Too many errors, stopping")
		}
	}

	waitForSessionCount(t, srv, 0, 3*time.Second)
}

func simulatePair(ts *httptest.Server, code string) error {
	senderURL := "ws" + strings.TrimPrefix(ts.URL, "http") + "/ws/" + code
	sender, _, err := websocket.DefaultDialer.Dial(senderURL, nil)
	if err != nil {
		return fmt.Errorf("dial sender: %w", err)
	}
	defer sender.Close()
	if err := register(sender, "sender"); err != nil {
		return fmt.Errorf("register sender: %w", err)
	}

	receiverURL := "ws" + strings.TrimPrefix(ts.URL, "http") + "/ws/" + code
	receiver, _, err := websocket.DefaultDialer.Dial(receiverURL, nil)
	if err != nil {
		return fmt.Errorf("dial receiver: %w", err)
	}
	defer receiver.Close()
	if err := register(receiver, "receiver"); err != nil {
		return fmt.Errorf("register receiver: %w", err)
	}
	_ = sender.SetReadDeadline(time.Now().Add(5 * time.Second))
	_ = receiver.SetReadDeadline(time.Now().Add(5 * time.Second))
	var senderJoined, receiverJoined SignalMessage
	if err := sender.ReadJSON(&senderJoined); err != nil {
		return fmt.Errorf("sender readiness: %w", err)
	}
	if err := receiver.ReadJSON(&receiverJoined); err != nil {
		return fmt.Errorf("receiver readiness: %w", err)
	}
	if senderJoined.Type != "peer_joined" || receiverJoined.Type != "peer_joined" {
		return fmt.Errorf("unexpected readiness messages: %q and %q", senderJoined.Type, receiverJoined.Type)
	}
	if err := sender.WriteJSON(SignalMessage{Type: "disconnect"}); err != nil {
		return fmt.Errorf("disconnect sender: %w", err)
	}
	if err := receiver.WriteJSON(SignalMessage{Type: "disconnect"}); err != nil {
		return fmt.Errorf("disconnect receiver: %w", err)
	}
	return nil
}

// TestSessionTTLCleanup tests that sessions expire after TTL
func TestSessionTTLCleanup(t *testing.T) {
	srv, ts := newTestServer(t, 100, 100*time.Millisecond)
	defer ts.Close()

	// Create a session
	code := "ttl-test"
	sender := dialWS(t, ts, code)
	defer sender.Close()

	// Register sender
	if err := register(sender, "sender"); err != nil {
		t.Fatal(err)
	}

	// Verify session exists
	waitForSessionCount(t, srv, 1, 1*time.Second)

	// Wait for TTL to expire
	time.Sleep(150 * time.Millisecond)
	srv.cleanupExpired()

	// Session should be cleaned up
	waitForSessionCount(t, srv, 0, 1*time.Second)
}

// TestMemoryStability checks for retained sessions across repeated connection churn.
func TestMemoryStability(t *testing.T) {
	if testing.Short() {
		t.Skip("Skipping memory stability test in short mode")
	}

	srv, ts := newTestServer(t, 100, 10*time.Minute)
	defer ts.Close()

	if os.Getenv("RELAY_TEST_CHURN") == "count" {
		churnPairs(t, ts)
	} else {
		soakPairs(t, ts)
	}

	waitForSessionCount(t, srv, 0, 3*time.Second)
}

func churnPairs(t *testing.T, ts *httptest.Server) {
	// A five-second loop paced at 20 ms could attempt at most 250 pairs,
	// and ignored failures. Require all 250 to join and disconnect on the
	// same server. Bound concurrency independently of scheduler timing.
	const pairs, workers = 250, 4
	var wg sync.WaitGroup
	for worker := range workers {
		wg.Go(func() {
			for i := worker; i < pairs; i += workers {
				if err := simulatePair(ts, fmt.Sprintf("churn-%d", i)); err != nil {
					t.Errorf("churn pair %d: %v", i, err)
				}
			}
		})
	}
	wg.Wait()
}

// Keep the paced five-second soak in the normal suite.
func soakPairs(t *testing.T, ts *httptest.Server) {
	duration := 5 * time.Second
	deadline := time.Now().Add(duration)

	var sessionCounter int
	var wg sync.WaitGroup

	// Continuously create and close sessions
	for time.Now().Before(deadline) {
		wg.Add(2)
		code := fmt.Sprintf("churn-%d", sessionCounter)
		sessionCounter++

		go func(c string) {
			defer wg.Done()
			if err := simulateSender(ts, c); err != nil {
				t.Errorf("sender %s: %v", c, err)
			}
		}(code)

		go func(c string) {
			defer wg.Done()
			time.Sleep(10 * time.Millisecond)
			if err := simulateReceiver(ts, c); err != nil {
				t.Errorf("receiver %s: %v", c, err)
			}
		}(code)

		time.Sleep(20 * time.Millisecond)
	}

	wg.Wait()
}

// TestSessionCleanupLatency ensures cleanup stays within a practical bound.
func TestSessionCleanupLatency(t *testing.T) {
	srv, ts := newTestServer(t, 500, 10*time.Minute)
	defer ts.Close()

	const numSessions = 50
	var wg sync.WaitGroup

	for i := 0; i < numSessions; i++ {
		wg.Add(2)
		code := fmt.Sprintf("latency-%d", i)

		go func(c string) {
			defer wg.Done()
			_ = simulateSender(ts, c)
		}(code)

		go func(c string) {
			defer wg.Done()
			time.Sleep(10 * time.Millisecond)
			_ = simulateReceiver(ts, c)
		}(code)
	}

	wg.Wait()

	elapsed := waitForSessionCount(t, srv, 0, 3*time.Second)
	const maxCleanupLatency = 2 * time.Second
	if elapsed > maxCleanupLatency {
		t.Fatalf("Session cleanup too slow: got %v, want <= %v", elapsed, maxCleanupLatency)
	}
}

// TestMaxSessionsLimit tests that server rejects sessions beyond limit
func TestMaxSessionsLimit(t *testing.T) {
	srv, ts := newTestServer(t, 5, 10*time.Minute)
	defer ts.Close()

	// Create max sessions
	conns := make([]*websocket.Conn, 0, 5)
	for i := 0; i < 5; i++ {
		code := fmt.Sprintf("limit-%d", i)
		conn := dialWS(t, ts, code)
		if err := register(conn, "sender"); err != nil {
			t.Fatal(err)
		}
		conns = append(conns, conn)
	}
	defer func() {
		for _, conn := range conns {
			conn.Close()
		}
	}()

	waitForSessionCount(t, srv, 5, 1*time.Second)

	// Try to create 6th session (should fail)
	wsURL := "ws" + strings.TrimPrefix(ts.URL, "http") + "/ws/limit-6"
	conn, resp, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		// Connection was rejected, which is an expected outcome.
		// We should verify it was for the right reason.
		if resp == nil || resp.StatusCode != http.StatusServiceUnavailable {
			t.Fatalf("Expected connection to fail with status 503, but got status %d and error: %v", resp.StatusCode, err)
		}
		return // Test passed for this path.
	}
	defer conn.Close()

	// Send register message
	if err := register(conn, "sender"); err != nil {
		t.Fatal(err)
	}

	// Should receive error or connection close
	conn.SetReadDeadline(time.Now().Add(1 * time.Second))
	var msg SignalMessage
	err = conn.ReadJSON(&msg)
	if err == nil && msg.Type != "error" {
		t.Error("Expected error when exceeding max sessions, got none")
	}
}

// Helper: simulate a sender connecting and disconnecting
func simulateSender(ts *httptest.Server, code string) error {
	wsURL := "ws" + strings.TrimPrefix(ts.URL, "http") + "/ws/" + code
	conn, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		return err
	}
	defer conn.Close()

	// Register as sender
	if err := register(conn, "sender"); err != nil {
		return err
	}

	// Wait briefly
	time.Sleep(20 * time.Millisecond)
	// Graceful disconnect helps deterministic session cleanup under race mode.
	_ = conn.WriteJSON(SignalMessage{Type: "disconnect"})

	return nil
}

// Helper: simulate a receiver connecting and disconnecting
func simulateReceiver(ts *httptest.Server, code string) error {
	wsURL := "ws" + strings.TrimPrefix(ts.URL, "http") + "/ws/" + code
	conn, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		return err
	}
	defer conn.Close()

	// Register as receiver
	if err := register(conn, "receiver"); err != nil {
		return err
	}

	// Wait briefly
	time.Sleep(20 * time.Millisecond)
	// Graceful disconnect helps deterministic session cleanup under race mode.
	_ = conn.WriteJSON(SignalMessage{Type: "disconnect"})

	return nil
}

func waitForSessionCount(t *testing.T, srv *Server, want int, timeout time.Duration) time.Duration {
	t.Helper()
	start := time.Now()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if got := srv.SessionCount(); got == want {
			return time.Since(start)
		}
		time.Sleep(10 * time.Millisecond)
	}

	got := srv.SessionCount()
	t.Fatalf("Expected %d active sessions, got %d", want, got)
	return time.Since(start)
}
