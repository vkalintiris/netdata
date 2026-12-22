// SPDX-License-Identifier: GPL-3.0-or-later

package ndmanager_test

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
	"golang.org/x/sys/unix"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
)

func TestFromEnv(t *testing.T) {
	socketpair := func(kind int) func(*testing.T) string {
		return func(t *testing.T) string {
			fds, err := unix.Socketpair(unix.AF_UNIX, kind, 0)
			require.NoError(t, err)
			t.Cleanup(func() { _ = unix.Close(fds[1]) })
			if kind != unix.SOCK_SEQPACKET { // the client owns the other kind
				t.Cleanup(func() { _ = unix.Close(fds[0]) })
			}
			return strconv.Itoa(fds[0])
		}
	}
	for name, tc := range map[string]struct {
		value   func(*testing.T) string
		wantErr string
	}{
		"channel":       {value: socketpair(unix.SOCK_SEQPACKET)},
		"other socket":  {value: socketpair(unix.SOCK_STREAM), wantErr: "is another kind of socket"},
		"not a number":  {value: func(*testing.T) string { return "3x" }, wantErr: "invalid syntax"},
		"empty":         {value: func(*testing.T) string { return "" }, wantErr: "invalid syntax"},
		"stdio":         {value: func(*testing.T) string { return "2" }, wantErr: "invalid descriptor 2"},
		"negative":      {value: func(*testing.T) string { return "-1" }, wantErr: "invalid descriptor -1"},
		"not open":      {value: func(*testing.T) string { return "1000000" }, wantErr: "bad file descriptor"},
		"not inherited": {value: func(*testing.T) string { return "unset" }},
		"regular file": {
			value: func(t *testing.T) string {
				f, err := os.Open(os.Args[0])
				require.NoError(t, err)
				t.Cleanup(func() { _ = f.Close() })
				return strconv.Itoa(int(f.Fd()))
			},
			wantErr: "socket operation on non-socket",
		},
	} {
		t.Run(name, func(t *testing.T) {
			value := tc.value(t)
			t.Setenv("NETDATA_MANAGER_FD", value)
			t.Setenv("NETDATA_MANAGER_PROGRAMS", " ndsudo  local-listeners ")
			if value == "unset" {
				require.NoError(t, os.Unsetenv("NETDATA_MANAGER_FD"))
				client, err := ndmanager.FromEnv()
				require.NoError(t, err)
				assert.Nil(t, client)
				assert.False(t, client.Offers("ndsudo"))
				assert.NotEmpty(t, os.Getenv("NETDATA_MANAGER_PROGRAMS"), "changed the environment without a channel")
				return
			}

			client, err := ndmanager.FromEnv()

			for _, variable := range []string{"NETDATA_MANAGER_FD", "NETDATA_MANAGER_PROGRAMS"} {
				_, isSet := os.LookupEnv(variable)
				assert.False(t, isSet, variable)
			}
			if tc.wantErr != "" {
				require.ErrorContains(t, err, "NETDATA_MANAGER_FD does not name a channel to nd-manager")
				assert.ErrorContains(t, err, tc.wantErr)
				assert.Nil(t, client)
				return
			}
			require.NoError(t, err)
			defer client.CloseForTests()
			for program, offered := range map[string]bool{
				"ndsudo": true, "local-listeners": true, "": false, "ndsud": false, "ndsudo  local-listeners": false,
			} {
				assert.Equal(t, offered, client.Offers(program), program)
			}
			fd, _ := strconv.Atoi(value)
			flags, err := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0)
			require.NoError(t, err)
			assert.Equal(t, unix.FD_CLOEXEC, flags&unix.FD_CLOEXEC, "children inherit the channel")
		})
	}
}

// request returns a request for "program" whose stdio is the null device.
func request(t testing.TB) ndmanager.Request {
	t.Helper()
	null, err := os.OpenFile(os.DevNull, os.O_RDWR, 0)
	require.NoError(t, err)
	t.Cleanup(func() { _ = null.Close() })
	return ndmanager.Request{
		Program: "program",
		Stdin:   null,
		Stdout:  null,
		Stderr:  null,
	}
}

func inode(t *testing.T, f *os.File) string {
	t.Helper()
	target, err := os.Readlink(fmt.Sprintf("/proc/self/fd/%d", f.Fd()))
	require.NoError(t, err)
	return target
}

func TestStartSendsTheRequest(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	t.Setenv("NETDATA_UPDATE_EVERY", "7 <&> é")
	t.Setenv("NETDATA_BROKEN", "\xff")
	t.Setenv("OTHER_NETDATA_X", "private")
	manager, client := ndmanagertest.New(t, "program")
	var files []*os.File
	var want []string
	for range 3 {
		r, w, err := os.Pipe()
		require.NoError(t, err)
		t.Cleanup(func() { _, _ = r.Close(), w.Close() })
		files = append(files, r, w)
		want = append(want, inode(t, r), inode(t, w))
	}

	p, err := client.Start(t.Context(), ndmanager.Request{
		Program:    "program",
		Args:       []string{"", "a b", "--x=é<", "'\"\\"},
		Stdin:      files[0],
		Stdout:     files[1],
		Stderr:     files[2],
		ExtraFiles: files[3:],
	})
	require.NoError(t, err)
	req := manager.Accept(t)

	assert.Equal(t, "program", req.Program)
	assert.Equal(t, []string{"", "a b", "--x=é<", "'\"\\"}, req.Args)
	assert.Equal(t, "7 <&> é", req.Env["NETDATA_UPDATE_EVERY"])
	for name := range req.Env {
		assert.True(t, strings.HasPrefix(name, "NETDATA_"), name)
		assert.NotContains(t, []string{"NETDATA_BROKEN", "NETDATA_MANAGER_FD", "NETDATA_MANAGER_PROGRAMS"}, name)
	}
	var got []string
	for _, f := range req.Files {
		got = append(got, inode(t, f))
		flags, err := unix.FcntlInt(f.Fd(), unix.F_GETFL, 0)
		require.NoError(t, err)
		assert.Zero(t, flags&unix.O_NONBLOCK, "programs expect blocking descriptors")
	}
	assert.Equal(t, want, got)

	req.Started()
	require.NoError(t, p.Started(t.Context()))
	req.Exited(0)
	status, err := p.Wait()
	require.NoError(t, err)
	assert.Equal(t, syscall.WaitStatus(0), status)
}

func TestStartRejectsWhatCannotBeSent(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	_, client := ndmanagertest.New(t, "program")
	for name, tc := range map[string]struct {
		change  func(*ndmanager.Request)
		wantErr string
	}{
		"too large":        {func(r *ndmanager.Request) { r.Args = []string{strings.Repeat("x", 64<<10)} }, "more than the 65536"},
		"invalid argument": {func(r *ndmanager.Request) { r.Args = []string{"a", "\xff"} }, "argument 2 is not valid UTF-8"},
		"no stdin":         {func(r *ndmanager.Request) { r.Stdin = nil }, "required"},
		"no stdout":        {func(r *ndmanager.Request) { r.Stdout = nil }, "required"},
		"no stderr":        {func(r *ndmanager.Request) { r.Stderr = nil }, "required"},
	} {
		t.Run(name, func(t *testing.T) {
			req := request(t)
			tc.change(&req)
			p, err := client.Start(t.Context(), req)
			require.ErrorContains(t, err, tc.wantErr)
			assert.Nil(t, p)
		})
	}
}

func TestStatus(t *testing.T) {
	const started, exited = `{"started":{"pid":42}}` + "\n", `{"exited":{"wait_status":256}}` + "\n"
	for name, tc := range map[string]struct {
		sent       []string // the connection ends after the last one
		wantStart  error
		wantWait   error
		wantStatus syscall.WaitStatus
	}{
		"exit":                    {sent: []string{started, exited}, wantStatus: 1 << 8},
		"signal":                  {sent: []string{started, `{"exited":{"wait_status":137}}` + "\n"}, wantStatus: 137},
		"both lines at once":      {sent: []string{started + exited}, wantStatus: 1 << 8},
		"partial lines":           {sent: []string{`{"star`, `ted":{"pid":42}}`, "\n" + `{"exited":{"wait`, `_status":256}}`, "\n"}, wantStatus: 1 << 8},
		"unknown details":         {sent: []string{`{"started":{"pid":42,"more":1}}` + "\n", exited}, wantStatus: 1 << 8},
		"nothing after the exit":  {sent: []string{started, exited, "garbage"}, wantStatus: 1 << 8},
		"dies before the answer":  {sent: nil, wantStart: ndmanager.ErrGone},
		"dies in the answer":      {sent: []string{`{"started":{"pid":42}}`}, wantStart: ndmanager.ErrGone},
		"dies while it runs":      {sent: []string{started}, wantWait: ndmanager.ErrGone},
		"dies in the exit":        {sent: []string{started, `{"exited":{"wait_status":0}}`}, wantWait: ndmanager.ErrGone},
		"exit without a start":    {sent: []string{exited}, wantStart: ndmanager.ErrProtocol},
		"started twice":           {sent: []string{started, started}, wantWait: ndmanager.ErrProtocol},
		"refused after the start": {sent: []string{started, `{"refused":{"reason":"x"}}` + "\n"}, wantWait: ndmanager.ErrProtocol},
		"not JSON":                {sent: []string{"started\n"}, wantStart: ndmanager.ErrProtocol},
		"empty line":              {sent: []string{"\n"}, wantStart: ndmanager.ErrProtocol},
		"unknown status":          {sent: []string{`{"paused":{"pid":42}}` + "\n"}, wantStart: ndmanager.ErrProtocol},
		"two statuses":            {sent: []string{`{"started":{"pid":42},"exited":{"wait_status":0}}` + "\n"}, wantStart: ndmanager.ErrProtocol},
		"no pid":                  {sent: []string{`{"started":{}}` + "\n"}, wantStart: ndmanager.ErrProtocol},
		"no reason":               {sent: []string{`{"refused":{}}` + "\n"}, wantStart: ndmanager.ErrProtocol},
		"no wait status":          {sent: []string{started, `{"exited":{}}` + "\n"}, wantWait: ndmanager.ErrProtocol},
		"stopped, not exited":     {sent: []string{started, `{"exited":{"wait_status":4991}}` + "\n"}, wantWait: ndmanager.ErrProtocol},
		"longest status":          {sent: []string{longStatus(64 << 10), exited}, wantStatus: 1 << 8},
		"answer is too long":      {sent: []string{longStatus(64<<10 + 1)}, wantStart: ndmanager.ErrProtocol},
		"exit is too long":        {sent: []string{started, strings.Repeat("x", 64<<10+1)}, wantWait: ndmanager.ErrProtocol},
		"long garbage":            {sent: []string{strings.Repeat("x", 60<<10) + "\n"}, wantStart: ndmanager.ErrProtocol},
		"long unknown status":     {sent: []string{`{"` + strings.Repeat("x", 60<<10) + `":{}}` + "\n"}, wantStart: ndmanager.ErrProtocol},
		"negative wait status":    {sent: []string{started, `{"exited":{"wait_status":-256}}` + "\n"}, wantWait: ndmanager.ErrProtocol},
	} {
		t.Run(name, func(t *testing.T) {
			ndmanagertest.CheckLeaks(t)
			manager, client := ndmanagertest.New(t, "program")
			p, err := client.Start(t.Context(), request(t))
			require.NoError(t, err)
			req := manager.Accept(t)

			for _, data := range tc.sent {
				req.Send(data)
				time.Sleep(time.Millisecond) // lets the client read each part by itself
			}
			req.Close()

			err = p.Started(t.Context())
			status, waitErr := p.Wait()
			if waitErr != nil {
				assert.Less(t, len(waitErr.Error()), 1000, "the log would get all that was sent")
			}
			if tc.wantStart != nil {
				require.ErrorIs(t, err, tc.wantStart)
				require.ErrorIs(t, waitErr, tc.wantStart)
				return
			}
			require.NoError(t, err)
			require.ErrorIs(t, waitErr, tc.wantWait)
			assert.Equal(t, tc.wantStatus, status)
		})
	}
}

// longStatus returns a valid answer of size bytes.
func longStatus(size int) string {
	const start, end = `{"started":{"pid":42,"more":"`, `"}}` + "\n"
	return start + strings.Repeat("x", size-len(start)-len(end)) + end
}

// A line that never ends must not fill the memory.
func TestEndlessStatus(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	manager, client := ndmanagertest.New(t, "program")
	p, err := client.Start(t.Context(), request(t))
	require.NoError(t, err)
	req := manager.Accept(t)
	req.Started()
	require.NoError(t, p.Started(t.Context()))

	req.Send(strings.Repeat("x", 1<<20))

	select {
	case <-p.Done():
	case <-time.After(5 * time.Second):
		t.Fatal("still reading")
	}
	_, err = p.Wait()
	require.ErrorIs(t, err, ndmanager.ErrProtocol)
	req.WaitStop(t)
}

func TestRefused(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	manager, client := ndmanagertest.New(t, "program")
	p, err := client.Start(t.Context(), request(t))
	require.NoError(t, err)

	manager.Accept(t).Refused(`"program" is <busy>`)

	want := &ndmanager.RefusedError{
		Program: "program",
		Reason:  `"program" is <busy>`,
	}
	assert.Equal(t, want, p.Started(t.Context()))
	_, err = p.Wait()
	assert.Equal(t, want, err)
	p.Stop() // must be harmless
}

func TestManagerDiesWithTheRequestUnread(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	manager, client := ndmanagertest.New(t, "program")
	p, err := client.Start(t.Context(), request(t))
	require.NoError(t, err)

	manager.Die()

	require.ErrorIs(t, p.Started(t.Context()), ndmanager.ErrGone)
	assert.True(t, client.Offers("program"), "a dead manager must not look like one that offers nothing")
	p, err = client.Start(t.Context(), request(t))
	require.ErrorIs(t, err, ndmanager.ErrGone)
	assert.Nil(t, p)
}

// An answer that comes too late still tells what became of the program.
func TestNoAnswer(t *testing.T) {
	refused := &ndmanager.RefusedError{
		Program: "program",
		Reason:  "busy",
	}
	for name, tc := range map[string]struct {
		late       func(*ndmanagertest.Request)
		wantErr    error
		wantStatus syscall.WaitStatus
	}{
		"refused": {late: func(r *ndmanagertest.Request) { r.Refused("busy") }, wantErr: refused},
		"started": {
			late: func(r *ndmanagertest.Request) {
				r.Started()
				r.Exited(syscall.WaitStatus(unix.SIGTERM))
			},
			wantStatus: syscall.WaitStatus(unix.SIGTERM),
		},
		"the rest of an answer": {late: func(r *ndmanagertest.Request) { r.Send(`"busy"}}` + "\n") }, wantErr: refused},
		"manager dies":          {late: (*ndmanagertest.Request).Close, wantErr: ndmanager.ErrGone},
	} {
		t.Run(name, func(t *testing.T) {
			ndmanagertest.CheckLeaks(t)
			manager, client := ndmanagertest.New(t, "program")
			client.SetAnswerTimeoutForTests(50 * time.Millisecond)
			p, err := client.Start(t.Context(), request(t))
			require.NoError(t, err)
			req := manager.Accept(t)
			if name == "the rest of an answer" {
				req.Send(`{"refused":{"reason":`)
			}

			require.ErrorIs(t, p.Started(t.Context()), ndmanager.ErrNoAnswer)
			req.WaitStop(t)
			time.Sleep(50 * time.Millisecond)
			select {
			case <-p.Done():
				t.Fatal("nobody can know yet what became of the program")
			default:
			}

			tc.late(req)
			status, err := p.Wait()
			assert.Equal(t, tc.wantErr, err)
			assert.Equal(t, tc.wantStatus, status)
			require.ErrorIs(t, p.Started(t.Context()), ndmanager.ErrNoAnswer, "the answer changed")
		})
	}
}

func TestAnswerTimeoutDoesNotLimitTheProgram(t *testing.T) {
	manager, client := ndmanagertest.New(t, "program")
	client.SetAnswerTimeoutForTests(100 * time.Millisecond)
	p, err := client.Start(t.Context(), request(t))
	require.NoError(t, err)
	req := manager.Accept(t)
	req.Started()
	require.NoError(t, p.Started(t.Context()))

	time.Sleep(200 * time.Millisecond)
	assert.False(t, req.StopRequested())
	req.Exited(0)
	_, err = p.Wait()
	require.NoError(t, err)
}

// A manager that hangs stops taking requests once the socket is full.
func TestFullQueue(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	manager, client := ndmanagertest.New(t, "program")
	client.SetAnswerTimeoutForTests(300 * time.Millisecond)
	req := request(t)
	req.Args = []string{strings.Repeat("x", 30<<10)}
	var err error
	for err == nil {
		_, err = client.Start(t.Context(), req)
	}
	require.ErrorIs(t, err, ndmanager.ErrNoAnswer)

	ctx, cancel := context.WithTimeout(t.Context(), 20*time.Millisecond)
	defer cancel()
	began := time.Now()
	_, err = client.Start(ctx, req)
	require.ErrorIs(t, err, context.DeadlineExceeded)
	assert.Less(t, time.Since(began), 250*time.Millisecond, "the context did not end the wait")

	// A queue that empties takes requests again.
	client.SetAnswerTimeoutForTests(5 * time.Second)
	time.AfterFunc(50*time.Millisecond, func() { manager.Serve(nil) })
	p, err := client.Start(t.Context(), req)
	require.NoError(t, err)
	var refused *ndmanager.RefusedError
	require.ErrorAs(t, p.Started(t.Context()), &refused)
}

func TestStop(t *testing.T) {
	for name, tc := range map[string]struct{ beforeAnswer bool }{
		"while it starts": {beforeAnswer: true},
		"while it runs":   {},
	} {
		t.Run(name, func(t *testing.T) {
			ndmanagertest.CheckLeaks(t)
			manager, client := ndmanagertest.New(t, "program")
			p, err := client.Start(t.Context(), request(t))
			require.NoError(t, err)
			req := manager.Accept(t)
			require.False(t, req.StopRequested())
			if !tc.beforeAnswer {
				req.Started()
				require.NoError(t, p.Started(t.Context()))
				require.False(t, req.StopRequested())
			}

			p.Stop()
			p.Stop()
			req.WaitStop(t)
			if tc.beforeAnswer {
				req.Started()
			}
			// The exit is reported all the same.
			req.Exited(syscall.WaitStatus(unix.SIGTERM))
			status, err := p.Wait()
			require.NoError(t, err)
			assert.Equal(t, unix.SIGTERM, status.Signal())
			p.Stop()
		})
	}
}

func TestStartedHonorsTheContext(t *testing.T) {
	manager, client := ndmanagertest.New(t, "program")
	p, err := client.Start(t.Context(), request(t))
	require.NoError(t, err)
	req := manager.Accept(t)
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	require.ErrorIs(t, p.Started(ctx), context.Canceled)
	req.Started()
	require.NoError(t, p.Started(t.Context()))
	_, err = client.Start(ctx, request(t))
	require.ErrorIs(t, err, context.Canceled)
}

// Starts, stops and exits race with each other, and each caller must get its own program's output and status.
func TestConcurrentUse(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	manager, client := ndmanagertest.New(t, "sh")
	manager.Serve(map[string]string{"sh": "/bin/sh"})
	var wg sync.WaitGroup
	for i := range 60 {
		wg.Go(func() {
			r, w, err := os.Pipe()
			if !assert.NoError(t, err) {
				return
			}
			defer r.Close()
			req := request(t)
			req.Program, req.Stdout = "sh", w
			req.Args = []string{"-c", fmt.Sprintf("echo %d; exit %d", i, i)}
			if i%3 == 1 {
				req.Args[1] = fmt.Sprintf("echo %d; exec sleep 100", i)
			}
			p, err := client.Start(t.Context(), req)
			_ = w.Close()
			if !assert.NoError(t, err) {
				return
			}
			switch i % 3 {
			case 0: // runs to its end
				assert.NoError(t, p.Started(t.Context()))
			case 1: // stopped while it runs
				line, _ := bufio.NewReader(r).ReadString('\n')
				assert.Equal(t, fmt.Sprintf("%d\n", i), line)
				p.Stop()
			case 2: // stopped at any time
				time.Sleep(time.Duration(i) * 50 * time.Microsecond)
				p.Stop()
			}
			status, err := p.Wait()
			assert.NoError(t, err)
			switch i % 3 {
			case 0:
				out, err := io.ReadAll(r)
				assert.NoError(t, err)
				assert.Equal(t, fmt.Sprintf("%d\n", i), string(out))
				assert.Equal(t, i, status.ExitStatus())
			case 1:
				assert.Equal(t, unix.SIGTERM, status.Signal())
			}
		})
	}
	wg.Wait()
}

// Ambient capabilities need privileges to raise, which a user namespace gives.
func TestKeepCapabilitiesPrivate(t *testing.T) {
	cmd := exec.Command(os.Args[0], "-test.run=^TestCapabilitiesHelper$", "-test.v")
	cmd.Env = append(os.Environ(), "NDMANAGER_CAPABILITIES_HELPER=1")
	cmd.SysProcAttr = &syscall.SysProcAttr{
		Cloneflags:  syscall.CLONE_NEWUSER,
		UidMappings: []syscall.SysProcIDMap{{ContainerID: 1000, HostID: os.Getuid(), Size: 1}},
		GidMappings: []syscall.SysProcIDMap{{ContainerID: 1000, HostID: os.Getgid(), Size: 1}},
		AmbientCaps: []uintptr{unix.CAP_NET_RAW},
	}
	out, err := cmd.CombinedOutput()
	if errors.Is(err, unix.EPERM) || errors.Is(err, unix.EACCES) || strings.Contains(string(out), "SKIP-CAPS") {
		t.Skipf("cannot raise ambient capabilities in a user namespace here: %v\n%s", err, out)
	}
	require.NoError(t, err, "%s", out)
	require.Contains(t, string(out), "--- PASS: TestCapabilitiesHelper")
}

func TestCapabilitiesHelper(t *testing.T) {
	if os.Getenv("NDMANAGER_CAPABILITIES_HELPER") == "" {
		t.Skip("run by TestKeepCapabilitiesPrivate")
	}
	netRaw := fmt.Sprintf("%016x", 1<<unix.CAP_NET_RAW)
	if threads(t)["CapAmb"][netRaw] == 0 {
		fmt.Println("SKIP-CAPS")
		return
	}
	// Threads blocked in system calls, and new ones appearing all the time.
	stop := make(chan struct{})
	var wg sync.WaitGroup
	for range 20 {
		wg.Go(func() {
			for {
				select {
				case <-stop:
					return
				default:
					_ = unix.Nanosleep(&unix.Timespec{Nsec: 100_000}, nil)
				}
			}
		})
	}
	time.Sleep(50 * time.Millisecond)

	err := ndmanager.KeepCapabilitiesPrivate()

	if err != nil {
		// This is what a build with cgo gets, and so every test with the race detector.
		require.ErrorIs(t, err, unix.ENOTSUP)
		assert.Zero(t, threads(t)["CapAmb"]["0000000000000000"])
	} else {
		time.Sleep(50 * time.Millisecond)
		got := threads(t)
		require.Greater(t, got["CapAmb"]["0000000000000000"], 5, "too few threads to prove anything")
		assert.Len(t, got["CapAmb"], 1, "a thread kept its ambient capabilities")
		assert.Equal(t, got["CapAmb"]["0000000000000000"], got["CapEff"][netRaw], "the process lost its capabilities")
		out, err := exec.Command("grep", "CapPrm", "/proc/self/status").Output()
		require.NoError(t, err)
		assert.Equal(t, "CapPrm:\t0000000000000000\n", string(out))
	}
	close(stop)
	wg.Wait()
}

// threads counts the threads of this process by the value of each of their capability sets.
func threads(t *testing.T) map[string]map[string]int {
	t.Helper()
	sets := map[string]map[string]int{"CapAmb": {}, "CapEff": {}}
	tasks, err := os.ReadDir("/proc/self/task")
	require.NoError(t, err)
	for _, task := range tasks {
		data, err := os.ReadFile("/proc/self/task/" + task.Name() + "/status")
		if err != nil {
			continue // the thread has ended
		}
		for line := range strings.Lines(string(data)) {
			if name, value, ok := strings.Cut(line, ":"); ok && sets[name] != nil {
				sets[name][strings.TrimSpace(value)]++
			}
		}
	}
	return sets
}
