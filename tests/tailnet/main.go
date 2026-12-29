// A Tailscale network of our own on the computer, for tests: the control server
// and the relay that Tailscale's own tests use. Nothing leaves the computer.
// Built inside a copy of fridolin's source, which knows these packages.
// It prints its port, then a line for each machine that signs in.
package main

import (
	"crypto/tls"
	"fmt"
	"log"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"regexp"

	"tailscale.com/derp/derpserver"
	"tailscale.com/tailcfg"
	"tailscale.com/tstest/integration/testcontrol"
	"tailscale.com/types/key"
	"tailscale.com/types/logger"
)

func listen() (net.Listener, int) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		log.Fatal(err)
	}
	return l, l.Addr().(*net.TCPAddr).Port
}
func main() {
	quiet := logger.Logf(func(string, ...any) {})
	if os.Getenv("LOUD") != "" {
		quiet = log.Printf
	}
	const here = "10.0.2.2" // the computer, as QEMU's machines see it
	relay := derpserver.New(key.NewNode(), quiet)
	l, relayPort := listen()
	s := httptest.NewUnstartedServer(derpserver.Handler(relay))
	s.Listener.Close()
	s.Listener = l
	s.Config.ErrorLog = logger.StdLogger(quiet)
	s.Config.TLSNextProto = map[string]func(*http.Server, *tls.Conn, http.Handler){}
	s.StartTLS()
	c, port := listen()
	control := &testcontrol.Server{
		Logf: quiet, ExplicitBaseURL: fmt.Sprintf("http://%s:%d", here, port), MagicDNSDomain: "test.ts.net", AllNodesSameUser: true, AllOnline: true, RequireAuth: true,
		DNSConfig: &tailcfg.DNSConfig{Proxied: true},
		DERPMap: &tailcfg.DERPMap{Regions: map[int]*tailcfg.DERPRegion{1: {RegionID: 1, RegionCode: "test", Nodes: []*tailcfg.DERPNode{{
			Name: "t1", RegionID: 1, HostName: here, IPv4: here, IPv6: "none", STUNPort: -1, DERPPort: relayPort, InsecureForTests: true}}}}},
	}
	fmt.Println(port)
	// Somebody who opens the link and signs in: GET /yes/LINK
	link := regexp.MustCompile(`^/yes/auth/.+`)
	log.Fatal(http.Serve(c, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if link.MatchString(r.URL.Path) {
			ok := control.CompleteAuth(control.BaseURL() + r.URL.Path[len("/yes"):])
			fmt.Println("signed in", ok)
			fmt.Fprintln(w, ok)
			return
		}
		control.ServeHTTP(w, r)
	})))
}
