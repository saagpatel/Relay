package main

import (
	"context"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"os/signal"
	"syscall"
	"time"
)

func main() {
	cfg, err := loadConfigFromEnv()
	if err != nil {
		log.Fatalf("server configuration error: %v", err)
	}

	addr := flag.String("addr", cfg.Addr, "listen address")
	printAddr := flag.Bool("print-listen-addr", false, "write the bound TCP address to stdout once after listening")
	maxSessions := flag.Int("max-sessions", cfg.MaxSessions, "maximum concurrent sessions")
	sessionTTL := flag.Duration("session-ttl", cfg.SessionTTL, "session time-to-live")
	relayRateLimit := flag.Int64("relay-rate-limit", cfg.RelayRateLimit, "relay rate limit in bytes/sec (default 10 MB/s)")
	stunAddr := flag.String("stun-addr", cfg.StunAddr, "UDP address that tells clients their outside address, for example 192.0.2.7:3478, or several with commas (default off)")
	trusted := flag.String("trusted-proxies", cfg.TrustedProxies, "reverse proxies whose X-Forwarded-For is believed, as addresses or networks with commas, for example 127.0.0.1,::1 (default none)")
	flag.Parse()
	if err := (serverConfig{Addr: *addr, MaxSessions: *maxSessions, SessionTTL: *sessionTTL, RelayRateLimit: *relayRateLimit}).validate(); err != nil {
		log.Fatalf("server configuration error: %v", err)
	}

	proxies, err := parseTrustedProxies(*trusted)
	if err != nil {
		log.Fatalf("trusted proxies (RELAY_TRUSTED_PROXIES) failed: %v", err)
	}

	srv := NewServer(*maxSessions, *sessionTTL, *relayRateLimit)
	srv.proxies = proxies

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	go srv.CleanupLoopContext(ctx, 60*time.Second)

	if err := startAddressResponder(ctx, *stunAddr); err != nil {
		log.Fatalf("address responder (RELAY_STUN_ADDR) failed: %v", err)
	}

	mux := newMux(srv)

	log.Printf("Relay signaling server starting on %s (max-sessions=%d, session-ttl=%s, relay-rate-limit=%d B/s)",
		*addr, *maxSessions, *sessionTTL, *relayRateLimit)

	httpServer := &http.Server{Addr: *addr, Handler: mux, ReadHeaderTimeout: 10 * time.Second}
	go func() {
		<-ctx.Done()
		srv.CloseAllSessions()
		shutdownCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		if err := httpServer.Shutdown(shutdownCtx); err != nil {
			log.Printf("server shutdown error: %v", err)
		}
	}()
	var announcement io.Writer
	if *printAddr {
		announcement = os.Stdout
	}
	if err := serveHTTP(httpServer, announcement); err != nil && err != http.ErrServerClosed {
		log.Fatalf("server failed: %v", err)
	}
}

// Let a test parent learn the port chosen by the kernel without ever
// releasing and reacquiring the socket. Normal startup stays unchanged.
func serveHTTP(server *http.Server, announcement io.Writer) error {
	if announcement == nil {
		return server.ListenAndServe()
	}
	listener, err := net.Listen("tcp", server.Addr)
	if err != nil {
		return err
	}
	if _, err := fmt.Fprintln(announcement, listener.Addr()); err != nil {
		listener.Close()
		return err
	}
	return server.Serve(listener)
}

// newMux wires the HTTP routes; tests use the same routes as the binary.
func newMux(srv *Server) *http.ServeMux {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /health", srv.HealthHandler)
	// Transitional compatibility path used by existing perf probes and legacy integrations.
	mux.HandleFunc("GET /api/health", srv.HealthHandler)
	// A sender connects to /ws and is allocated a nameplate; a receiver joins
	// /ws/{nameplate}. The words of the transfer code never reach the server.
	mux.HandleFunc("GET /ws", srv.WebSocketHandler)
	mux.HandleFunc("GET /ws/{code}", srv.WebSocketHandler)
	return mux
}
