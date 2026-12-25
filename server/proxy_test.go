package main

import (
	"bytes"
	"log"
	"net/http"
	"net/http/httptest"
	"net/http/httputil"
	"net/netip"
	"net/url"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/gorilla/websocket"
)

func mustTrust(t *testing.T, setting string) trustedProxies {
	t.Helper()
	list, err := parseTrustedProxies(setting)
	if err != nil {
		t.Fatal(err)
	}
	return list
}

func TestParseTrustedProxies(t *testing.T) {
	for _, empty := range []string{"", "  "} {
		if list := mustTrust(t, empty); list != nil {
			t.Errorf("%q trusts %v", empty, list)
		}
	}
	list := mustTrust(t, "127.0.0.1, ::1,10.1.0.0/16,2001:db8:5::/48,::ffff:192.0.2.9")
	for address, want := range map[string]bool{
		"127.0.0.1": true, "127.0.0.2": false, "::1": true, "::ffff:127.0.0.1": true,
		"10.1.255.1": true, "10.2.0.1": false, "2001:db8:5::7%en0": true, "2001:db8:6::7": false,
		"192.0.2.9": true,
	} {
		if got := list.contains(netip.MustParseAddr(address)); got != want {
			t.Errorf("contains(%s) = %v, want %v", address, got, want)
		}
	}
	for _, wrong := range []string{
		"*", "true", "all", "localhost", "127.0.0.1:8080", "127.0.0.1 ::1", "127.0.0.1,", ",", "10.0.0.0/33",
		"0.0.0.0", "::", "0.0.0.0/0", "::/0", "10.0.0.5/8", "::ffff:10.0.0.0/104", "fe80::1%en0", "10.0.0.0/",
	} {
		if list, err := parseTrustedProxies(wrong); err == nil || list != nil {
			t.Errorf("%q was accepted as %v", wrong, list)
		}
	}
}

func TestClientFromForwardedFor(t *testing.T) {
	trusted := mustTrust(t, "127.0.0.1,::1,10.0.0.0/24,198.51.100.200")
	const unknown = ""
	tests := []struct {
		name  string
		lines []string
		want  string
	}{
		{"one entry", []string{"203.0.113.5"}, "203.0.113.5"},
		{"false entries on the left", []string{"192.0.2.66, 10.0.0.1, 203.0.113.5"}, "203.0.113.5"},
		{"rubbish on the left", []string{"<script>,,\x00, 203.0.113.5"}, "203.0.113.5"},
		{"a lot on the left", []string{strings.Repeat("9", 1<<19) + "," + strings.Repeat(",", 1<<19) + "203.0.113.5"}, "203.0.113.5"},
		{"two proxies in a row", []string{"192.0.2.66, 203.0.113.5, 10.0.0.7"}, "203.0.113.5"},
		{"a proxy with a public address", []string{"203.0.113.5,198.51.100.200,10.0.0.7"}, "203.0.113.5"},
		{"several lines", []string{"192.0.2.66", "203.0.113.5", "10.0.0.7, 127.0.0.1"}, "203.0.113.5"},
		{"a false line first", []string{"192.0.2.66, 192.0.2.67", "203.0.113.5"}, "203.0.113.5"},
		{"tabs and spaces", []string{"192.0.2.66,\t 203.0.113.5 \t"}, "203.0.113.5"},
		{"with a port", []string{"203.0.113.5:61234"}, "203.0.113.5"},
		{"IPv6", []string{"2001:db8::5"}, "2001:db8::5"},
		{"IPv6 in brackets", []string{"[2001:db8::5]"}, "2001:db8::5"},
		{"IPv6 with a port", []string{"[2001:db8::5]:61234"}, "2001:db8::5"},
		{"IPv6 with a zone", []string{"2001:db8::5%eth0"}, "2001:db8::5"},
		{"IPv6 with zone, brackets and port", []string{"[2001:db8::5%eth0]:443"}, "2001:db8::5"},
		{"IPv4 inside IPv6", []string{"::ffff:203.0.113.5"}, "203.0.113.5"},
		{"a trusted proxy as IPv4 inside IPv6", []string{"203.0.113.5, ::ffff:10.0.0.7"}, "203.0.113.5"},

		{"no header", nil, unknown},
		{"empty", []string{""}, unknown},
		{"only trusted proxies", []string{"10.0.0.7, 127.0.0.1"}, unknown},
		{"nothing at the right end", []string{"203.0.113.5,"}, unknown},
		{"an empty last line", []string{"203.0.113.5", ""}, unknown},
		{"rubbish behind a trusted proxy", []string{"203.0.113.5, unknown, 10.0.0.7"}, unknown},
		{"oversized", []string{"203.0.113.5, " + strings.Repeat("1", 1<<16)}, unknown},
		{"an oversized zone", []string{"2001:db8::5%" + strings.Repeat("x", 100)}, unknown},
		{"half a bracket", []string{"[2001:db8::5"}, unknown},
		{"a name", []string{"client.example"}, unknown},
		{"a wrong port", []string{"203.0.113.5:99999"}, unknown},
		{"private, such as a proxy that is not named", []string{"203.0.113.5, 10.9.0.1"}, unknown},
		{"private IPv6", []string{"fd00::5"}, unknown},
		{"loopback", []string{"127.0.0.9"}, unknown},
		{"link-local", []string{"fe80::5%eth0"}, unknown},
		{"shared by a provider", []string{"100.64.0.5"}, unknown},
		{"unspecified", []string{"0.0.0.0"}, unknown},
		{"broadcast", []string{"255.255.255.255"}, unknown},
		{"multicast", []string{"ff0e::5"}, unknown},
		{"6to4", []string{"2002:a00:1::1"}, unknown},
		{"Teredo", []string{"2001:0:1::1"}, unknown},
		{"this network", []string{"0.1.2.3"}, unknown},
		{"for protocols", []string{"192.0.0.8"}, unknown},
		{"for speed tests", []string{"198.18.0.1"}, unknown},
		{"never given out", []string{"240.0.0.1"}, unknown},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			got, ok := trusted.client(test.lines)
			if ok != (test.want != unknown) || (ok && got.String() != test.want) {
				t.Fatalf("got %v, %v, want %q", got, ok, test.want)
			}
		})
	}
}

// startProxy is a small reverse proxy on loopback. It adds whom it was called
// by at the right end of X-Forwarded-For. A proxy at the edge is given an
// address to pretend, because here every caller is on loopback. With ownLine it
// adds a line of its own, as some proxies do.
func startProxy(t *testing.T, target, pretend string, ownLine bool) string {
	t.Helper()
	to, err := url.Parse(target)
	if err != nil {
		t.Fatal(err)
	}
	proxy := httptest.NewServer(&httputil.ReverseProxy{Rewrite: func(r *httputil.ProxyRequest) {
		r.SetURL(to)
		caller := pretend
		if caller == "" {
			caller = netip.MustParseAddrPort(r.In.RemoteAddr).Addr().String()
		}
		before := r.In.Header.Values(forwardedForHeader)
		if ownLine || len(before) == 0 {
			r.Out.Header[forwardedForHeader] = append(before[:len(before):len(before)], caller)
		} else {
			r.Out.Header[forwardedForHeader] = []string{strings.Join(before, ", ") + ", " + caller}
		}
	}})
	t.Cleanup(proxy.Close)
	return proxy.URL
}

// meet lets a sender with a QUIC port and a receiver without one join over
// entry. It returns what each is told about the other, and the receiver's port.
func meet(t *testing.T, entry string, header http.Header) (ofSender, ofReceiver PeerInfo, receiverPort int) {
	t.Helper()
	dial := func(reg SignalMessage) *websocket.Conn {
		conn, _, err := websocket.DefaultDialer.Dial("ws"+strings.TrimPrefix(entry, "http")+"/ws/proxy-test", header)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = conn.Close() })
		_ = conn.SetReadDeadline(time.Now().Add(5 * time.Second))
		reg.Type = "register"
		if err := conn.WriteJSON(reg); err != nil {
			t.Fatal(err)
		}
		return conn
	}
	sender := dial(SignalMessage{Role: "sender", PeerInfo: &PeerInfo{
		PublicIP: "192.0.2.99", PublicPort: 99, LocalIP: "192.168.1.5", LocalPort: 50123,
	}})
	receiver := dial(SignalMessage{Role: "receiver"})
	toReceiver, toSender := readMsg(t, receiver), readMsg(t, sender)
	if toReceiver.PeerInfo == nil || toSender.PeerInfo == nil {
		t.Fatalf("no peer info in %+v and %+v", toReceiver, toSender)
	}
	port := netip.MustParseAddrPort(receiver.LocalAddr().String()).Port()
	return *toReceiver.PeerInfo, *toSender.PeerInfo, int(port)
}

func TestPeersAreToldTheRightAddress(t *testing.T) {
	const client = "203.0.113.5"
	lie := http.Header{forwardedForHeader: {"192.0.2.66", "192.0.2.67, 127.0.0.1"}}
	local := PeerInfo{LocalIP: "192.168.1.5", LocalPort: 50123}
	at := func(ip string, port int) PeerInfo {
		return PeerInfo{PublicIP: ip, PublicPort: port, LocalIP: local.LocalIP, LocalPort: local.LocalPort}
	}
	direct := func(_ *testing.T, server string) string { return server }
	oneProxy := func(t *testing.T, server string) string { return startProxy(t, server, client, false) }

	tests := []struct {
		name    string
		trusted string
		header  http.Header
		entry   func(t *testing.T, server string) string
		sender  PeerInfo
		// receiverIP is told with the port of the connection only where the
		// server sees it itself. Otherwise the port is 0.
		receiverIP string
	}{
		{"default, no header", "", nil, direct, at("127.0.0.1", 50123), "127.0.0.1"},
		{"default, a header changes nothing", "", lie, direct, at("127.0.0.1", 50123), "127.0.0.1"},
		{"a header from somebody who is not trusted", "10.0.0.0/8", lie, direct, at("127.0.0.1", 50123), "127.0.0.1"},
		{"one proxy", "127.0.0.1", nil, oneProxy, at(client, 50123), client},
		{"one proxy, the client lies", "127.0.0.1", lie, oneProxy, at(client, 50123), client},
		{"two proxies, own lines, the client lies", "127.0.0.1", lie, func(t *testing.T, server string) string {
			return startProxy(t, startProxy(t, server, "", true), client, true)
		}, at(client, 50123), client},
		{"IPv6", "127.0.0.1", lie, func(t *testing.T, server string) string {
			return startProxy(t, server, "[2001:db8::5%en0]:61234", false)
		}, at("2001:db8::5", 50123), "2001:db8::5"},
		{"a trusted proxy that sends no header", "127.0.0.1", nil, direct, at(noAddress, 0), noAddress},
		{"a trusted proxy that sends rubbish", "127.0.0.1", nil, func(t *testing.T, server string) string {
			return startProxy(t, server, "unknown", false)
		}, at(noAddress, 0), noAddress},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			var logged bytes.Buffer
			log.SetOutput(&logged)
			defer log.SetOutput(os.Stderr)
			srv, ts := newTestServer(t, 10, time.Minute)
			defer ts.Close()
			defer srv.CloseAllSessions()
			srv.proxies = mustTrust(t, test.trusted)

			ofSender, ofReceiver, port := meet(t, test.entry(t, ts.URL), test.header)
			if ofSender != test.sender {
				t.Errorf("the receiver is told %+v, want %+v", ofSender, test.sender)
			}
			want := PeerInfo{PublicIP: test.receiverIP}
			if test.receiverIP == "127.0.0.1" {
				want.PublicPort = port
			}
			if ofReceiver != want {
				t.Errorf("the sender is told %+v, want %+v", ofReceiver, want)
			}
			// Said once for both, and without an address.
			lines := 0
			if test.receiverIP == noAddress {
				lines = 1
			}
			if text := logged.String(); strings.Count(text, "\n") != lines || strings.Contains(text, "127.0.0.1") {
				t.Errorf("logged %q", text)
			}
		})
	}
}
