// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"bytes"
	"context"
	"encoding/binary"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/netdata/netdata/go/plugins/pkg/confopt"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/collecttest"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

// The answers of CUPS 2.4.10, without destinations and with six destinations and five jobs.
var (
	dataConfigJSON, _       = os.ReadFile("testdata/config.json")
	dataConfigYAML, _       = os.ReadFile("testdata/config.yaml")
	dataNoDestinations, _   = os.ReadFile("testdata/destinations-none.ipp")
	dataNoJobs, _           = os.ReadFile("testdata/jobs-none.ipp")
	dataBusyDestinations, _ = os.ReadFile("testdata/destinations-busy.ipp")
	dataBusyJobs, _         = os.ReadFile("testdata/jobs-busy.ipp")
)

func TestTestData(t *testing.T) {
	for name, data := range map[string][]byte{
		"dataConfigJSON":       dataConfigJSON,
		"dataConfigYAML":       dataConfigYAML,
		"dataNoDestinations":   dataNoDestinations,
		"dataNoJobs":           dataNoJobs,
		"dataBusyDestinations": dataBusyDestinations,
		"dataBusyJobs":         dataBusyJobs,
	} {
		require.NotEmpty(t, data, name)
	}
}

func TestCollector_ConfigurationSerialize(t *testing.T) {
	collecttest.TestConfigurationSerialize(t, New(), dataConfigJSON, dataConfigYAML)
}

// fakeCUPS answers the two requests of the collector.
type fakeCUPS struct {
	destinations []byte
	jobs         []byte
	contentType  string
	httpStatus   int
	jobsStatus   int
	requests     int
}

func busyCUPS() *fakeCUPS {
	return &fakeCUPS{
		destinations: dataBusyDestinations,
		jobs:         dataBusyJobs,
	}
}

func (f *fakeCUPS) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	f.requests++
	var body bytes.Buffer
	_, _ = body.ReadFrom(r.Body)
	if r.Method != http.MethodPost || r.URL.Path != "/" || r.Header.Get("Content-Type") != "application/ipp" ||
		!strings.HasPrefix(r.Host, "localhost") && !strings.HasPrefix(r.Host, "127.0.0.1") {
		http.Error(w, "a request that cupsd refuses", http.StatusBadRequest)
		return
	}
	if f.httpStatus != 0 {
		w.WriteHeader(f.httpStatus)
		return
	}
	contentType := "application/ipp"
	if f.contentType != "" {
		contentType = f.contentType
	}
	w.Header().Set("Content-Type", contentType)
	switch binary.BigEndian.Uint16(body.Bytes()[2:]) {
	case ippOpCupsGetPrinters:
		_, _ = w.Write(f.destinations)
	case ippOpGetJobs:
		if f.jobsStatus != 0 {
			w.WriteHeader(f.jobsStatus)
			return
		}
		_, _ = w.Write(f.jobs)
	}
}

// newTestCollector returns a collector that sees no cupsd process and no plugin of version 2.
func newTestCollector(t *testing.T) *Collector {
	t.Setenv("NETDATA_PLUGINS_DIR", t.TempDir())
	t.Setenv("NETDATA_USER_PLUGINS_DIRS", "")
	c := New()
	c.sockets = nil
	c.idle.find = func(int) []scheduler { return nil }
	c.idle.isListening = func(string) bool { return false }
	return c
}

func startOnSocket(t *testing.T, handler http.Handler) string {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("CUPS has no socket on Windows")
	}
	// The path of a socket has a limit of about 100 bytes, which t.TempDir can exceed.
	dir, err := os.MkdirTemp("", "cups")
	require.NoError(t, err)
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	path := filepath.Join(dir, "cups.sock")
	listener, err := net.Listen("unix", path)
	require.NoError(t, err)
	server := &httptest.Server{
		Listener: listener,
		Config: &http.Server{
			Handler: handler,
		},
	}
	server.Start()
	t.Cleanup(server.Close)
	return path
}

func startOnNetwork(t *testing.T, handler http.Handler) string {
	t.Helper()
	server := httptest.NewServer(handler)
	t.Cleanup(server.Close)
	return server.URL
}

func TestCollector_Init(t *testing.T) {
	tests := map[string]struct {
		url         string
		tlsCA       string
		wantAddress string
		wantRequest string
		wantErr     string
	}{
		"no URL": {},
		"socket": {
			url:         "unix:///run/cups/cups.sock",
			wantAddress: "unix:///run/cups/cups.sock",
			wantRequest: "http://localhost/",
		},
		"default port, and a path that cupsd does not have": {
			url:         "http://print.example.com/printers",
			wantAddress: "http://print.example.com/printers",
			wantRequest: "http://print.example.com:631/",
		},
		"IPv6 with a port": {
			url:         "https://[2001:db8::1]:8631",
			wantAddress: "https://[2001:db8::1]:8631",
			wantRequest: "https://[2001:db8::1]:8631/",
		},
		"IPv6 without a port": {
			url:         "http://[2001:db8::1]",
			wantAddress: "http://[2001:db8::1]",
			wantRequest: "http://[2001:db8::1]:631/",
		},
		"relative path of a socket": {
			url:     "unix://cups.sock",
			wantErr: "needs an absolute path",
		},
		"ipp is not a scheme that the collector has": {
			url:     "ipp://print.example.com",
			wantErr: "unsupported URL scheme 'ipp'",
		},
		"no host": {
			url:     "http://",
			wantErr: "host",
		},
		"a CA file that does not exist": {
			url:     "https://print.example.com",
			tlsCA:   "/nonexistent",
			wantErr: "/nonexistent",
		},
	}

	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			c := newTestCollector(t)
			c.URL = test.url
			c.TLSCA = test.tlsCA

			err := c.Init(context.Background())
			if test.wantErr != "" {
				require.ErrorContains(t, err, test.wantErr)
				return
			}
			require.NoError(t, err)
			if test.url == "" {
				assert.Nil(t, c.client)
				return
			}
			assert.Equal(t, test.wantAddress, c.client.address)
			assert.Equal(t, test.wantRequest, c.client.requestURL)
		})
	}
}

func TestCollector_Init_CPlugin(t *testing.T) {
	withPlugin := t.TempDir()
	path := filepath.Join(withPlugin, "cups.plugin")
	if runtime.GOOS == "windows" {
		path += ".exe"
	}
	require.NoError(t, os.WriteFile(path, nil, 0o750))

	tests := map[string]struct {
		pluginsDir     string
		userPluginDirs string
		url            string
		wantErr        bool
	}{
		"installed": {
			pluginsDir: withPlugin,
			wantErr:    true,
		},
		"installed in a directory of the user": {
			pluginsDir:     t.TempDir(),
			userPluginDirs: t.TempDir() + " " + withPlugin,
			wantErr:        true,
		},
		"installed, and an address in the configuration": {
			pluginsDir: withPlugin,
			url:        "http://print.example.com:631",
		},
		"not installed": {
			pluginsDir: t.TempDir(),
		},
	}

	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			c := newTestCollector(t)
			t.Setenv("NETDATA_PLUGINS_DIR", test.pluginsDir)
			t.Setenv("NETDATA_USER_PLUGINS_DIRS", test.userPluginDirs)
			c.URL = test.url

			err := c.Init(context.Background())
			if test.wantErr {
				require.ErrorContains(t, err, path+" is installed")
			} else {
				require.NoError(t, err)
			}
		})
	}
}

func TestCollector_Collect_Busy(t *testing.T) {
	c := newTestCollector(t)
	c.sockets = []string{
		"/nonexistent",
		startOnSocket(t, busyCUPS()),
	}
	require.NoError(t, c.Init(context.Background()))
	require.NoError(t, c.Check(context.Background()))

	collected, err := collecttest.CollectScalarSeries(c)
	require.NoError(t, err)
	want := map[string]float64{
		"destinations_accepting_jobs": 5,
		"destinations_idle":           4,
		"destinations_printing":       1,
		"destinations_shared":         5,
		"destinations_stopped":        1,
		"destinations_total":          6,
		"jobs_held":                   2,
		"jobs_held_kilobytes":         403,
		"jobs_pending":                2,
		"jobs_pending_kilobytes":      403,
		"jobs_processing":             1,
		"jobs_processing_kilobytes":   403,
	}
	jobs := map[string]jobCounts{
		"busy": {
			pending: jobGroup{
				number:    1,
				kilobytes: 396,
			},
			processing: jobGroup{
				number:    1,
				kilobytes: 403,
			},
		},
		"class1": {
			held: jobGroup{
				number:    1,
				kilobytes: 7,
			},
		},
		"idle": {
			held: jobGroup{
				number:    1,
				kilobytes: 396,
			},
		},
		"rejects": {},
		"stopped": {
			pending: jobGroup{
				number:    1,
				kilobytes: 7,
			},
		},
		"unshared": {},
	}
	for name, counts := range jobs {
		for state, group := range map[string]jobGroup{
			"pending":    counts.pending,
			"held":       counts.held,
			"processing": counts.processing,
		} {
			want["destination_jobs_"+state+`{destination="`+name+`"}`] = float64(group.number)
			want["destination_jobs_"+state+`_kilobytes{destination="`+name+`"}`] = float64(group.kilobytes)
		}
	}
	assert.Equal(t, want, collected)
	collecttest.AssertChartCoverage(t, c, collecttest.ChartCoverageExpectation{})
}

func TestCollector_Check(t *testing.T) {
	deny := func(change func(f *fakeCUPS)) *fakeCUPS {
		f := busyCUPS()
		change(f)
		return f
	}
	tests := map[string]struct {
		server  *fakeCUPS
		wantErr string
	}{
		"destinations and jobs": {
			server: busyCUPS(),
		},
		"no destinations": {
			server: &fakeCUPS{
				destinations: dataNoDestinations,
				jobs:         dataNoJobs,
			},
		},
		"access denied": {
			server:  deny(func(f *fakeCUPS) { f.httpStatus = http.StatusForbidden }),
			wantErr: "the server answered with the HTTP status 403",
		},
		"only encrypted connections": {
			server:  deny(func(f *fakeCUPS) { f.httpStatus = http.StatusUpgradeRequired }),
			wantErr: "use 'https://' in 'url'",
		},
		"redirect": {
			server:  deny(func(f *fakeCUPS) { f.httpStatus = http.StatusFound }),
			wantErr: "the server answered with the HTTP status 302",
		},
		"another web server": {
			server:  deny(func(f *fakeCUPS) { f.contentType = "text/html" }),
			wantErr: "it is not a CUPS server",
		},
		"only the jobs fail": {
			server:  deny(func(f *fakeCUPS) { f.jobsStatus = http.StatusInternalServerError }),
			wantErr: "get the jobs",
		},
		"response without an end": {
			server:  deny(func(f *fakeCUPS) { f.jobs = f.jobs[:len(f.jobs)-1] }),
			wantErr: "the IPP response ends too early",
		},
		"response over the limit": {
			server: deny(func(f *fakeCUPS) {
				f.destinations = append(bytes.Clone(f.destinations), make([]byte, maxResponseSize)...)
			}),
			wantErr: "read the response",
		},
	}

	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			c := newTestCollector(t)
			c.URL = startOnNetwork(t, test.server)
			require.NoError(t, c.Init(context.Background()))

			err := c.Check(context.Background())
			if test.wantErr != "" {
				require.ErrorContains(t, err, test.wantErr)
				require.ErrorContains(t, err, c.URL)
			} else {
				require.NoError(t, err)
			}
		})
	}
}

func TestCollector_Check_NoCUPS(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	require.NoError(t, err)
	url := "http://" + listener.Addr().String()
	require.NoError(t, listener.Close())

	c := newTestCollector(t)
	c.URL = url
	require.NoError(t, c.Init(context.Background()))
	require.Error(t, c.Check(context.Background()))
}

func TestCollector_Check_Timeout(t *testing.T) {
	release := make(chan struct{})
	url := startOnNetwork(t, http.HandlerFunc(func(http.ResponseWriter, *http.Request) { <-release }))
	t.Cleanup(func() { close(release) })

	c := newTestCollector(t)
	c.URL = url
	c.Timeout = confopt.Duration(50 * time.Millisecond)
	require.NoError(t, c.Init(context.Background()))
	require.Error(t, c.Check(context.Background()))
}

// By default, CUPS makes its own certificate, which is not trusted without configuration.
func TestCollector_Check_TLS(t *testing.T) {
	server := httptest.NewUnstartedServer(busyCUPS())
	server.Config.ErrorLog = log.New(io.Discard, "", 0)
	server.StartTLS()
	t.Cleanup(server.Close)

	for _, skipVerify := range []bool{false, true} {
		c := newTestCollector(t)
		c.URL = server.URL
		c.InsecureSkipVerify = skipVerify
		require.NoError(t, c.Init(context.Background()))
		err := c.Check(context.Background())
		if skipVerify {
			require.NoError(t, err)
		} else {
			require.ErrorContains(t, err, "certificate")
		}
	}
}

// ippResponse encodes groups of attributes. A value has its tag in the first byte.
func ippResponse(groupTag byte, groups ...map[string]string) []byte {
	data := []byte{2, 0, 0, 0, 0, 0, 0, 1}
	for _, group := range groups {
		data = append(data, groupTag)
		for name, value := range group {
			data = appendIPPAttribute(data, value[0], name, value[1:])
		}
	}
	return append(data, ippTagEnd)
}

func testDestination(name string) map[string]string {
	return map[string]string{
		"printer-name":              "\x42" + name,
		"printer-uri-supported":     "\x45ipp://localhost/printers/x",
		"printer-is-accepting-jobs": "\x22\x01",
		"printer-is-shared":         "\x22\x00",
		"printer-state":             "\x23\x00\x00\x00\x03",
	}
}

func testJob(uri string, state byte, size string) map[string]string {
	return map[string]string{
		"job-id":          "\x21\x00\x00\x00\x07",
		"job-k-octets":    "\x21" + size,
		"job-printer-uri": "\x45" + uri,
		"job-state":       "\x23\x00\x00\x00" + string([]byte{state}),
	}
}

func collectState(t *testing.T, server *fakeCUPS) *serverState {
	t.Helper()
	c := newTestCollector(t)
	c.URL = startOnNetwork(t, server)
	require.NoError(t, c.Init(context.Background()))
	require.NoError(t, c.Check(context.Background()))
	return c.last
}

func TestCollector_Destinations(t *testing.T) {
	notConfigured := testDestination("discovered")
	delete(notConfigured, "printer-uri-supported")
	noName := testDestination("")
	unknownState := testDestination("odd")
	unknownState["printer-state"] = "\x23\x00\x00\x00\x09"

	state := collectState(t, &fakeCUPS{
		destinations: ippResponse(4, testDestination("a"), notConfigured, noName, unknownState),
		jobs:         dataNoJobs,
	})
	assert.Equal(t, destinationCounts{
		idle:      1,
		total:     2,
		accepting: 2,
	}, state.destinations)
	assert.Equal(t, map[string]*jobCounts{
		"a":   {},
		"odd": {},
	}, state.jobsByDestination)
	assert.False(t, state.hasActiveJobs)
}

func TestCollector_Jobs(t *testing.T) {
	state := collectState(t, &fakeCUPS{
		destinations: ippResponse(4, testDestination("Büro 1"), testDestination("idle")),
		jobs: ippResponse(2,
			testJob("ipp://localhost/printers/B%C3%BCro%201", 3, "\x7f\xff\xff\xff"),
			testJob("ipp://localhost/printers/B%C3%BCro%201", 3, "\x7f\xff\xff\xff"),
			testJob("ipp://localhost/printers/100%", 4, "\xff\xff\xff\xff"),
			testJob("ipp://localhost/printers/idle", 6, "\x00\x00\x00\x05"),
			testJob("", 3, "\x00\x00\x00\x05"),
		),
	})
	assert.Equal(t, map[string]*jobCounts{
		"Büro 1": {
			pending: jobGroup{
				number:    2,
				kilobytes: 2 * (1<<31 - 1),
			},
		},
		"100%": {
			held: jobGroup{
				number: 1,
			},
		},
		"idle": {},
	}, state.jobsByDestination)
}

// A stopped job keeps cupsd awake, so that the collector does not have to wait.
func TestCollector_StoppedJobIsActive(t *testing.T) {
	state := collectState(t, &fakeCUPS{
		destinations: ippResponse(4, testDestination("a")),
		jobs:         ippResponse(2, testJob("ipp://localhost/printers/a", 6, "\x00\x00\x00\x05")),
	})
	assert.True(t, state.hasActiveJobs)
	assert.Equal(t, jobCounts{}, state.jobs)
}

func TestCollector_Collect_FailureIsAGap(t *testing.T) {
	server := busyCUPS()
	c := newTestCollector(t)
	c.URL = startOnNetwork(t, server)
	require.NoError(t, c.Init(context.Background()))
	require.NoError(t, c.Check(context.Background()))

	server.jobsStatus = http.StatusInternalServerError
	collected, err := collecttest.CollectScalarSeries(c)
	require.Error(t, err)
	assert.Empty(t, collected)

	server.jobsStatus = 0
	collected, err = collecttest.CollectScalarSeries(c)
	require.NoError(t, err)
	assert.EqualValues(t, 6, collected["destinations_total"])
}

// onDemandCUPS is a server that systemd starts on a default socket.
type onDemandCUPS struct {
	*fakeCUPS
	collector   *Collector
	isRunning   bool
	isListening bool
}

func newOnDemandCUPS(t *testing.T, server *fakeCUPS) *onDemandCUPS {
	t.Helper()
	o := &onDemandCUPS{
		fakeCUPS:    server,
		collector:   newTestCollector(t),
		isRunning:   true,
		isListening: true,
	}
	c := o.collector
	c.sockets = []string{startOnSocket(t, server)}
	c.idle.isListening = func(string) bool { return o.isListening }
	c.idle.find = func(int) []scheduler {
		if !o.isRunning {
			return nil
		}
		return []scheduler{{
			pid:           10,
			exitsWhenIdle: true,
		}}
	}
	return o
}

func (o *onDemandCUPS) start(t *testing.T) {
	t.Helper()
	require.NoError(t, o.collector.Init(context.Background()))
	require.NoError(t, o.collector.Check(context.Background()))
}

// asked returns the number of requests for the next collections.
func (o *onDemandCUPS) asked(t *testing.T, cycles int, wantErr error) int {
	t.Helper()
	before := o.requests
	for range cycles {
		_, err := collecttest.CollectScalarSeries(o.collector)
		require.ErrorIs(t, err, wantErr)
	}
	return o.requests - before
}

func idleCUPS() *fakeCUPS {
	return &fakeCUPS{
		destinations: ippResponse(4, testDestination("a")),
		jobs:         dataNoJobs,
	}
}

func TestCollector_Collect_Sleeping(t *testing.T) {
	o := newOnDemandCUPS(t, idleCUPS())
	o.start(t)
	o.isRunning = false
	o.collector.idle.answeredAt = time.Now().Add(-time.Minute)
	assert.Zero(t, o.asked(t, 3, nil), "a request starts cupsd")

	o.isListening = false
	assert.NotZero(t, o.asked(t, 1, nil), "nobody listens for cupsd, so that it does not sleep")
}

// "systemctl stop cups" can leave cups.socket active.
func TestCollector_Collect_Stopped(t *testing.T) {
	o := newOnDemandCUPS(t, idleCUPS())
	o.start(t)
	o.isRunning = false
	assert.Zero(t, o.asked(t, 3, errSchedulerEnded), "a request starts cupsd again")
	o.isRunning = true
	assert.NotZero(t, o.asked(t, 1, nil))
}

func TestCollector_Collect_AsksAgain(t *testing.T) {
	printing := testDestination("a")
	printing["printer-state"] = "\x23\x00\x00\x00\x04"
	temporary := testDestination("a")
	temporary["printer-is-temporary"] = "\x22\x01"
	notTemporary := testDestination("a")
	notTemporary["printer-is-temporary"] = "\x22\x00"

	tests := map[string]struct {
		destination map[string]string
		change      func(t *testing.T, c *Collector)
		wantAsk     bool
	}{
		"idle": {
			destination: notTemporary,
		},
		"the last job ended between the two requests": {
			destination: printing,
			wantAsk:     true,
		},
		"temporary queue": {
			destination: temporary,
			wantAsk:     true,
		},
		"url with a link to the default socket": {
			destination: notTemporary,
			change: func(t *testing.T, c *Collector) {
				// Next to the directory, because of the limit for the path of a socket.
				link := filepath.Dir(c.sockets[0]) + "-link"
				require.NoError(t, os.Symlink(filepath.Dir(c.sockets[0]), link))
				t.Cleanup(func() { _ = os.Remove(link) })
				c.URL = "unix://" + filepath.Join(link, "cups.sock")
			},
		},
		"url with another socket": {
			destination: notTemporary,
			change: func(t *testing.T, c *Collector) {
				c.URL = "unix://" + c.sockets[0]
				c.sockets = []string{startOnSocket(t, idleCUPS())}
			},
			wantAsk: true,
		},
	}

	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			o := newOnDemandCUPS(t, &fakeCUPS{
				destinations: ippResponse(4, test.destination),
				jobs:         dataNoJobs,
			})
			if test.change != nil {
				test.change(t, o.collector)
			}
			o.start(t)
			want := 0
			if test.wantAsk {
				want = 6
			}
			assert.Equal(t, want, o.asked(t, 3, nil))
		})
	}
}

// If the socket fails or is missing for one cycle, the job must not stay on the network, where its requests keep cupsd awake.
func TestCollector_Collect_ReturnsToTheSocket(t *testing.T) {
	onSocket, onNetwork := busyCUPS(), busyCUPS()
	c := newTestCollector(t)
	c.sockets = []string{startOnSocket(t, onSocket)}
	c.networkURL = startOnNetwork(t, onNetwork)
	require.NoError(t, c.Init(context.Background()))

	onSocket.httpStatus = http.StatusServiceUnavailable
	require.NoError(t, c.Check(context.Background()))
	assert.Equal(t, 2, onNetwork.requests)

	sockets := c.sockets
	c.sockets = nil
	c.last = nil
	require.NoError(t, c.Check(context.Background()))
	assert.Equal(t, 4, onNetwork.requests)

	c.sockets = sockets
	onSocket.httpStatus = 0
	c.last = nil
	require.NoError(t, c.Check(context.Background()))
	assert.Equal(t, 4, onNetwork.requests)
	assert.Equal(t, 3, onSocket.requests)
}

func TestCollector_ChartLimit(t *testing.T) {
	groups := func(names ...string) []byte {
		var destinations []map[string]string
		for _, name := range names {
			destinations = append(destinations, testDestination(name))
		}
		return ippResponse(4, destinations...)
	}
	names := make([]string, 0, maxDestinationCharts+10)
	for i := range cap(names) {
		names = append(names, fmt.Sprintf("m%04d", i))
	}
	server := &fakeCUPS{
		destinations: groups(names...),
		jobs:         ippResponse(2, testJob("ipp://localhost/printers/zz-last", 3, "\x00\x00\x00\x05")),
	}
	c := newTestCollector(t)
	c.URL = startOnNetwork(t, server)
	require.NoError(t, c.Init(context.Background()))

	require.NoError(t, c.Check(context.Background()))
	first := c.last.jobsByDestination
	assert.Len(t, first, maxDestinationCharts)
	assert.Equal(t, len(names), c.last.destinations.total)
	assert.Equal(t, 1, c.last.jobs.pending.number, "the job of a destination without charts")
	assert.Contains(t, first, names[0])
	assert.NotContains(t, first, "zz-last")
	assert.True(t, c.warnedLimit)

	// A new name that is first in the order gets no chart of another one. A deleted one makes room.
	c.last = nil
	server.destinations = groups(append([]string{"a"}, names...)...)
	require.NoError(t, c.Check(context.Background()))
	assert.Equal(t, first, c.last.jobsByDestination)

	c.last = nil
	server.destinations = groups(append([]string{"a"}, names[1:]...)...)
	require.NoError(t, c.Check(context.Background()))
	assert.Contains(t, c.last.jobsByDestination, "a")
	assert.Contains(t, c.last.jobsByDestination, names[maxDestinationCharts-1])
	assert.Len(t, c.last.jobsByDestination, maxDestinationCharts)
}

// With "JobPrivateValues all", cupsd sends only these two attributes.
func TestCollector_PrivateJob(t *testing.T) {
	private := testJob("ipp://localhost/printers/a", 0, "")
	delete(private, "job-state")
	delete(private, "job-k-octets")
	state := collectState(t, &fakeCUPS{
		destinations: ippResponse(4, testDestination("a")),
		jobs:         ippResponse(2, private, private),
	})
	assert.Equal(t, jobCounts{
		pending: jobGroup{
			number: 2,
		},
	}, state.jobs)
}
