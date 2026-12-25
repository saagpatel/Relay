package main

import (
	"fmt"
	"os"
	"strconv"
	"time"
)

type serverConfig struct {
	Addr           string
	MaxSessions    int
	SessionTTL     time.Duration
	RelayRateLimit int64
	// StunAddr is the UDP address of the address responder, or several with
	// commas between them. Empty means off.
	StunAddr string
	// TrustedProxies are the reverse proxies whose X-Forwarded-For is
	// believed, as addresses or networks with commas. Empty means none.
	TrustedProxies string
}

func loadConfigFromEnv() (serverConfig, error) {
	cfg := serverConfig{
		Addr:           ":8080",
		MaxSessions:    1000,
		SessionTTL:     10 * time.Minute,
		RelayRateLimit: 10 * 1024 * 1024,
	}

	if value, ok := os.LookupEnv("RELAY_ADDR"); ok && value != "" {
		cfg.Addr = value
	}

	if value, ok := os.LookupEnv("RELAY_MAX_SESSIONS"); ok && value != "" {
		parsed, err := strconv.Atoi(value)
		if err != nil {
			return serverConfig{}, fmt.Errorf("invalid RELAY_MAX_SESSIONS: %w", err)
		}
		cfg.MaxSessions = parsed
	}

	if value, ok := os.LookupEnv("RELAY_SESSION_TTL"); ok && value != "" {
		parsed, err := time.ParseDuration(value)
		if err != nil {
			return serverConfig{}, fmt.Errorf("invalid RELAY_SESSION_TTL: %w", err)
		}
		cfg.SessionTTL = parsed
	}

	if value, ok := os.LookupEnv("RELAY_RATE_LIMIT"); ok && value != "" {
		parsed, err := strconv.ParseInt(value, 10, 64)
		if err != nil {
			return serverConfig{}, fmt.Errorf("invalid RELAY_RATE_LIMIT: %w", err)
		}
		cfg.RelayRateLimit = parsed
	}
	cfg.StunAddr = os.Getenv("RELAY_STUN_ADDR")
	cfg.TrustedProxies = os.Getenv("RELAY_TRUSTED_PROXIES")
	if err := cfg.validate(); err != nil {
		return serverConfig{}, err
	}

	return cfg, nil
}

func (cfg serverConfig) validate() error {
	if cfg.MaxSessions <= 0 {
		return fmt.Errorf("RELAY_MAX_SESSIONS must be positive")
	}
	if cfg.SessionTTL <= 0 {
		return fmt.Errorf("RELAY_SESSION_TTL must be positive")
	}
	if cfg.RelayRateLimit <= 0 {
		return fmt.Errorf("RELAY_RATE_LIMIT must be positive")
	}
	return nil
}
