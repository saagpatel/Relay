package main

import (
	"strings"
	"testing"
	"time"
)

func TestLoadConfigFromEnvDefaults(t *testing.T) {
	t.Setenv("RELAY_ADDR", "")
	t.Setenv("RELAY_MAX_SESSIONS", "")
	t.Setenv("RELAY_SESSION_TTL", "")
	t.Setenv("RELAY_RATE_LIMIT", "")
	t.Setenv("RELAY_STUN_ADDR", "")
	t.Setenv("RELAY_TRUSTED_PROXIES", "")

	cfg, err := loadConfigFromEnv()
	if err != nil {
		t.Fatalf("expected default config, got error: %v", err)
	}

	if cfg.Addr != ":8080" {
		t.Fatalf("expected default addr, got %q", cfg.Addr)
	}
	if cfg.MaxSessions != 1000 {
		t.Fatalf("expected default max sessions, got %d", cfg.MaxSessions)
	}
	if cfg.SessionTTL != 10*time.Minute {
		t.Fatalf("expected default ttl, got %s", cfg.SessionTTL)
	}
	if cfg.RelayRateLimit != 10*1024*1024 {
		t.Fatalf("expected default relay limit, got %d", cfg.RelayRateLimit)
	}
	if cfg.TrustedProxies != "" {
		t.Fatalf("expected no trusted proxies, got %q", cfg.TrustedProxies)
	}
	if cfg.StunAddr != "" {
		t.Fatalf("expected the address responder to be off, got %q", cfg.StunAddr)
	}
}

func TestLoadConfigFromEnvOverrides(t *testing.T) {
	t.Setenv("RELAY_ADDR", "127.0.0.1:9090")
	t.Setenv("RELAY_MAX_SESSIONS", "25")
	t.Setenv("RELAY_SESSION_TTL", "45m")
	t.Setenv("RELAY_RATE_LIMIT", "2048")
	t.Setenv("RELAY_STUN_ADDR", "192.0.2.7:3478")
	t.Setenv("RELAY_TRUSTED_PROXIES", "127.0.0.1")

	cfg, err := loadConfigFromEnv()
	if err != nil {
		t.Fatalf("expected env overrides, got error: %v", err)
	}

	if cfg.Addr != "127.0.0.1:9090" {
		t.Fatalf("expected env addr, got %q", cfg.Addr)
	}
	if cfg.MaxSessions != 25 {
		t.Fatalf("expected env max sessions, got %d", cfg.MaxSessions)
	}
	if cfg.SessionTTL != 45*time.Minute {
		t.Fatalf("expected env ttl, got %s", cfg.SessionTTL)
	}
	if cfg.RelayRateLimit != 2048 {
		t.Fatalf("expected env relay limit, got %d", cfg.RelayRateLimit)
	}
	if cfg.TrustedProxies != "127.0.0.1" {
		t.Fatalf("expected env trusted proxies, got %q", cfg.TrustedProxies)
	}
	if cfg.StunAddr != "192.0.2.7:3478" {
		t.Fatalf("expected env address responder, got %q", cfg.StunAddr)
	}
}

func TestLoadConfigFromEnvRejectsInvalidValues(t *testing.T) {
	t.Setenv("RELAY_MAX_SESSIONS", "abc")

	_, err := loadConfigFromEnv()
	if err == nil {
		t.Fatal("expected invalid env error, got nil")
	}
	if !strings.Contains(err.Error(), "RELAY_MAX_SESSIONS") {
		t.Fatalf("expected env name in error, got %v", err)
	}
}

func TestLoadConfigFromEnvRejectsNonpositiveValues(t *testing.T) {
	tests := []struct {
		name  string
		value string
	}{
		{"RELAY_MAX_SESSIONS", "0"},
		{"RELAY_SESSION_TTL", "-1s"},
		{"RELAY_RATE_LIMIT", "-1"},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			t.Setenv(test.name, test.value)
			if _, err := loadConfigFromEnv(); err == nil || !strings.Contains(err.Error(), test.name) {
				t.Fatalf("expected %s validation error, got %v", test.name, err)
			}
		})
	}
}
