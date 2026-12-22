// SPDX-License-Identifier: GPL-3.0-or-later

package ndexec

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
	"golang.org/x/sys/unix"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
)

// useFakeManager makes a fake nd-manager offer ndsudo for the rest of the test. A direct start of ndsudo or nd-run,
// which must not happen, fails the test.
func useFakeManager(t *testing.T) *ndmanagertest.Manager {
	t.Helper()
	ndmanagertest.CheckLeaks(t)
	t.Setenv("GORACE", "atexit_sleep_ms=0")
	marker := filepath.Join(t.TempDir(), "started-directly")
	helper := filepath.Join(t.TempDir(), "helper")
	require.NoError(t, os.WriteFile(helper, []byte("#!/bin/sh\ntouch '"+marker+"'\n"), 0700))
	t.Cleanup(SetRunnerPathsForTests(helper, helper))
	t.Cleanup(func() {
		_, err := os.Stat(marker)
		assert.ErrorIs(t, err, os.ErrNotExist, "a program nd-manager offers was started directly")
	})
	fake, client := ndmanagertest.New(t, ndsudoProgram)
	t.Cleanup(SetManagerForTests(client))
	return fake
}

// serveNDSudo makes the fake nd-manager run the program at path as ndsudo.
func serveNDSudo(t *testing.T, path string) *ndmanagertest.Manager {
	t.Helper()
	fake := useFakeManager(t)
	fake.Serve(map[string]string{ndsudoProgram: path})
	return fake
}

func TestInitManager(t *testing.T) {
	t.Cleanup(SetManagerForTests(nil))
	require.NoError(t, InitManager(), "nothing to do, and nothing to report in a build with cgo either")
	assert.False(t, Managed(ndsudoProgram))

	t.Setenv("NETDATA_MANAGER_FD", "1000000")
	t.Setenv("NETDATA_MANAGER_PROGRAMS", ndsudoProgram)
	require.Error(t, InitManager())
	assert.False(t, Managed(ndsudoProgram))

	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_SEQPACKET, 0)
	require.NoError(t, err)
	defer syscall.Close(fds[0])
	t.Setenv("NETDATA_MANAGER_FD", strconv.Itoa(fds[1]))
	t.Setenv("NETDATA_MANAGER_PROGRAMS", ndsudoProgram)
	require.NoError(t, InitManager())
	defer manager.CloseForTests()
	assert.True(t, Managed(ndsudoProgram))
	assert.False(t, Managed("nd-run"))
}

// A program the policy gives capabilities but no programs gets no channel.
func TestInitManagerClearsAmbientCapabilities(t *testing.T) {
	for name, variables := range map[string][]string{
		"no channel":  nil,
		"bad channel": {"NETDATA_MANAGER_FD=1000000"},
	} {
		t.Run(name, func(t *testing.T) {
			// Ambient capabilities need privileges to raise, which a user namespace gives.
			cmd := exec.Command(os.Args[0], "-test.run=^TestInitManagerHelper$", "-test.v")
			cmd.Env = append(append(os.Environ(), "NDEXEC_INIT_MANAGER_HELPER=1"), variables...)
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
			require.Contains(t, string(out), "--- PASS: TestInitManagerHelper")
		})
	}
}

func TestInitManagerHelper(t *testing.T) {
	if os.Getenv("NDEXEC_INIT_MANAGER_HELPER") == "" {
		t.Skip("run by TestInitManagerClearsAmbientCapabilities")
	}
	permittedInChild := func() string {
		out, err := exec.Command("grep", "CapPrm", "/proc/self/status").Output()
		require.NoError(t, err)
		return strings.TrimSpace(strings.TrimPrefix(string(out), "CapPrm:"))
	}
	const none = "0000000000000000"
	if permittedInChild() == none {
		fmt.Println("SKIP-CAPS")
		return
	}
	_, badChannel := os.LookupEnv("NETDATA_MANAGER_FD")

	err := InitManager()

	assert.False(t, Managed(ndsudoProgram))
	if badChannel {
		require.ErrorContains(t, err, "NETDATA_MANAGER_FD")
	}
	if errors.Is(err, unix.ENOTSUP) {
		// This is what a build with cgo gets, and so every test with the race detector.
		require.ErrorContains(t, err, "programs started by this process inherit its capabilities")
		assert.NotEqual(t, none, permittedInChild())
		return
	}
	if !badChannel {
		require.NoError(t, err)
	}
	assert.Equal(t, none, permittedInChild())
}

func TestManagedRunNDSudoResult(t *testing.T) {
	for name, tc := range map[string]struct {
		mode       string
		wantOut    string
		wantExit   int
		wantStderr string
	}{
		"success":                {mode: "success"},
		"output and exit status": {mode: "output", wantOut: "stdout\n", wantExit: 1, wantStderr: "exit status 1 (stderr: stderr)"},
	} {
		t.Run(name, func(t *testing.T) {
			serveNDSudo(t, os.Args[0])
			args := ownedHelperArgs(tc.mode, t.TempDir())

			out, cmd, err := RunNDSudoWithCmd(nil, 5*time.Second, args[0], args[1:]...)

			wantCmd := strings.Join(append([]string{defaultRunner.ndSudoPath}, args...), " ")
			assert.Equal(t, wantCmd, cmd)
			assert.Equal(t, tc.wantOut, string(out))
			if tc.wantExit == 0 {
				require.NoError(t, err)
				return
			}
			var exitErr ExitError
			require.ErrorAs(t, err, &exitErr)
			assert.Equal(t, tc.wantExit, exitErr.ExitCode())
			assert.EqualError(t, err, "RunNDSudo: "+wantCmd+": "+tc.wantStderr)
		})
	}
}

// Callers must not be able to tell who waited for the command.
func TestManagedExitErrorEqualsExecExitError(t *testing.T) {
	for _, script := range []string{"exit 1", "exit 255", "kill -9 $$", "kill -TERM $$", "ulimit -c 0; kill -SEGV $$"} {
		t.Run(script, func(t *testing.T) {
			serveNDSudo(t, "/bin/sh")
			var want *exec.ExitError
			require.ErrorAs(t, exec.Command("/bin/sh", "-c", script).Run(), &want)
			p, err := StartNDSudoProcess(t.Context(), ProcessOptions{}, "-c", script)
			require.NoError(t, err)

			var got managedExitError
			require.ErrorAs(t, p.Wait(), &got)

			assert.Equal(t, want.Error(), got.Error())
			assert.Equal(t, want.ExitCode(), got.ExitCode())
			assert.Equal(t, want.Sys(), got.Sys())
		})
	}
	assert.Equal(t, "signal: aborted (core dumped)", managedExitError{0x80 | 6}.Error())
}

func TestManagedRunTimeout(t *testing.T) {
	const timeout = 200 * time.Millisecond
	for name, tc := range map[string]struct {
		script   string
		unreaped bool // the command outlives the run
	}{
		"ends when asked":        {script: "echo out; echo err >&2; exec sleep 100"},
		"must be killed":         {script: "trap '' TERM; echo out; echo err >&2; while :; do sleep 0.05; done", unreaped: true},
		"descendant that writes": {script: "echo out; echo err >&2; (while :; do echo x >/dev/null; sleep 0.05; done) & exec sleep 100"},
	} {
		t.Run(name, func(t *testing.T) {
			serveNDSudo(t, "/bin/sh")
			run := func() (string, time.Duration, error) {
				began := time.Now()
				out, err := RunNDSudo(nil, timeout, "-c", tc.script)
				return string(out), time.Since(began), err
			}

			out, elapsed, err := run()
			require.ErrorIs(t, err, context.DeadlineExceeded)
			assert.ErrorContains(t, err, "context deadline exceeded (stderr: err)")
			assert.Equal(t, "out\n", out)
			assert.GreaterOrEqual(t, elapsed, timeout)
			assert.Less(t, elapsed, timeout+ndsudoExitWait+time.Second)

			_, _, err = run()
			if !tc.unreaped {
				require.ErrorIs(t, err, context.DeadlineExceeded)
				return
			}
			require.ErrorIs(t, err, ErrPreviousRunNotExited)
			// Unlike a direct run, the command is killed.
			require.Eventually(t, func() bool {
				_, _, err := run()
				return !errors.Is(err, ErrPreviousRunNotExited)
			}, 5*time.Second, 20*time.Millisecond)
		})
	}
}

func TestManagedRunRefused(t *testing.T) {
	fake := useFakeManager(t)
	fake.Serve(nil)

	out, err := RunNDSudo(nil, 5*time.Second, "command")
	var refused *ndmanager.RefusedError
	require.ErrorAs(t, err, &refused)
	assert.Empty(t, out)

	p, err := StartNDSudoProcess(t.Context(), ProcessOptions{}, "command")
	require.ErrorAs(t, err, &refused)
	assert.Nil(t, p)

	// A refused run is over: the same command may be tried again, and nobody waits for its exit.
	quickest := time.Hour
	for range 10 {
		began := time.Now()
		_, err = RunNDSudo(nil, 5*time.Second, "command")
		require.ErrorAs(t, err, &refused)
		quickest = min(quickest, time.Since(began))
	}
	assert.Less(t, quickest, ndsudoExitWait)
}

func TestManagedStartsFailWithTheManager(t *testing.T) {
	useFakeManager(t).Die()

	_, err := RunNDSudo(nil, time.Second, "command")
	require.ErrorIs(t, err, ndmanager.ErrGone)
	_, err = RunManaged(t.Context(), nil, time.Second, ndsudoProgram)
	require.ErrorIs(t, err, ndmanager.ErrGone)
	_, err = StartNDSudoProcess(t.Context(), ProcessOptions{}, "command")
	require.ErrorIs(t, err, ndmanager.ErrGone)
	_, err = StartManagedProcess(t.Context(), ProcessOptions{}, ndsudoProgram)
	require.ErrorIs(t, err, ndmanager.ErrGone)
	a := NewAcquisition(t.TempDir(), "job")
	for range 2 { // the first failure must not keep the job
		_, err = a.StartNDSudo(t.Context(), ProcessOptions{}, "tegrastats")
		require.ErrorIs(t, err, ndmanager.ErrGone)
		require.NotErrorIs(t, err, ErrSupervisedUnavailable, "permits unprivileged collection")
	}
}

func TestManagedRunSurvivesTheDeathOfTheManager(t *testing.T) {
	for name, answer := range map[string]bool{"before the answer": false, "while the command runs": true} {
		t.Run(name, func(t *testing.T) {
			fake := useFakeManager(t)
			done := make(chan error, 1)
			go func() {
				_, err := RunNDSudo(nil, 5*time.Second, "command")
				done <- err
			}()
			req := fake.Accept(t)
			wantStderr := ""
			if answer {
				req.Started()
				wantStderr = "last words"
				_, _ = req.Files[2].WriteString(wantStderr)
			}
			req.Close()
			err := <-done
			require.ErrorIs(t, err, ndmanager.ErrGone)
			assert.ErrorContains(t, err, "(stderr: "+wantStderr+")")
		})
	}
}

func TestManagedRunHonorsTheTimeoutOfAHungManager(t *testing.T) {
	fake := useFakeManager(t)
	began := time.Now()
	_, err := RunNDSudo(nil, 100*time.Millisecond, "command")
	require.ErrorIs(t, err, context.DeadlineExceeded)
	require.ErrorIs(t, err, ndmanager.ErrNoAnswer, "looks like a command that is too slow")
	assert.Less(t, time.Since(began), time.Second)
	_, err = RunNDSudo(nil, 100*time.Millisecond, "command")
	require.ErrorIs(t, err, ErrPreviousRunNotExited, "requests pile up")
	req := fake.Accept(t)
	req.WaitStop(t)
}

// A manager that hangs stops taking requests at some point, and then the request itself cannot be sent.
func TestManagedRunWithAFullQueue(t *testing.T) {
	useFakeManager(t)
	for i := 0; ; i++ {
		_, err := RunNDSudo(nil, 20*time.Millisecond, strconv.Itoa(i), strings.Repeat("x", 30<<10))
		require.ErrorIs(t, err, context.DeadlineExceeded)
		require.ErrorIs(t, err, ndmanager.ErrNoAnswer)
		if strings.Contains(err.Error(), "ask nd-manager for") {
			return
		}
		require.Less(t, i, 1000)
	}
}

// A run without a timeout must not wait forever either.
func TestManagedRunWithoutAnAnswer(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	fake, client := ndmanagertest.New(t, ndsudoProgram)
	client.SetAnswerTimeoutForTests(50 * time.Millisecond)
	t.Cleanup(SetManagerForTests(client))
	run := func() error {
		_, err := RunNDSudo(nil, 0, "command")
		return err
	}
	require.ErrorIs(t, run(), ndmanager.ErrNoAnswer)
	require.ErrorIs(t, run(), ErrPreviousRunNotExited)
	fake.Accept(t).Refused("late")
	fake.Serve(nil)
	require.Eventually(t, func() bool { return managedStartRefused(run()) }, 3*time.Second, 5*time.Millisecond)
}

func TestRunManagedCanceledByTheCaller(t *testing.T) {
	serveNDSudo(t, "/bin/sh")
	cause := errors.New("the job was stopped")
	ctx, cancel := context.WithCancelCause(t.Context())
	time.AfterFunc(100*time.Millisecond, func() { cancel(cause) })

	out, err := RunManaged(ctx, nil, 5*time.Second, ndsudoProgram, "-c", "echo out; exec sleep 100")

	require.EqualError(t, err, "RunManaged: ndsudo -c echo out; exec sleep 100: the job was stopped (stderr: )")
	assert.Equal(t, "out\n", string(out))
}

func TestRunManagedCanceledBeforeTheAnswer(t *testing.T) {
	useFakeManager(t)
	ctx, cancel := context.WithCancelCause(t.Context())
	time.AfterFunc(50*time.Millisecond, func() { cancel(errors.New("the job was stopped")) })
	_, err := RunManaged(ctx, nil, 5*time.Second, ndsudoProgram)
	require.EqualError(t, err, "RunManaged: ndsudo: the job was stopped (stderr: )")
}

func TestManagedRunFailed(t *testing.T) {
	refused := fmt.Errorf("run: %w", &ndmanager.RefusedError{})
	useFakeManager(t)
	for name, tc := range map[string]struct {
		program string
		err     error
		want    bool
	}{
		"refused":                  {err: refused, want: true},
		"no answer":                {err: fmt.Errorf("run: %w", ndmanager.ErrNoAnswer), want: true},
		"gone":                     {err: fmt.Errorf("run: %w", ndmanager.ErrGone), want: true},
		"protocol":                 {err: fmt.Errorf("run: %w", ndmanager.ErrProtocol), want: true},
		"previous run":             {err: fmt.Errorf("run: %w", ErrPreviousRunNotExited), want: true},
		"success":                  {},
		"command failed":           {err: managedExitError{1 << 8}},
		"command too slow":         {err: context.DeadlineExceeded},
		"canceled":                 {err: context.Canceled},
		"previous run, no manager": {program: "other", err: ErrPreviousRunNotExited},
	} {
		t.Run(name, func(t *testing.T) {
			program := tc.program
			if program == "" {
				program = ndsudoProgram
			}
			assert.Equal(t, tc.want, ManagedRunFailed(program, tc.err))
		})
	}
}

func TestManagedProcessTermination(t *testing.T) {
	for _, action := range []string{"leader exit", "cancel", "close"} {
		t.Run(action, func(t *testing.T) {
			serveNDSudo(t, os.Args[0])
			dir := t.TempDir()
			mode := "parent-wait"
			if action == "leader exit" {
				mode = "parent-exit"
			}
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			args := ownedHelperArgs(mode, dir)
			p, err := StartNDSudoProcess(ctx, ProcessOptions{}, args[0], args[1:]...)
			require.NoError(t, err)
			require.Eventually(t, func() bool {
				_, err := os.Stat(filepath.Join(dir, "parent-ready"))
				return err == nil
			}, 3*time.Second, time.Millisecond)

			switch action {
			case "leader exit":
				require.NoError(t, p.Wait())
			case "cancel":
				cancel()
				requireManagedSignal(t, p.Wait(), syscall.SIGTERM)
			case "close":
				requireManagedSignal(t, p.Close(), syscall.SIGTERM)
			}
			time.Sleep(1300 * time.Millisecond)
			_, err = os.Stat(filepath.Join(dir, "escaped"))
			assert.ErrorIs(t, err, os.ErrNotExist, "a descendant survived")
		})
	}
}

func requireManagedSignal(t *testing.T, err error, sig syscall.Signal) {
	t.Helper()
	var exitErr managedExitError
	require.ErrorAs(t, err, &exitErr)
	assert.Equal(t, sig, exitErr.status.Signal())
	assert.Equal(t, -1, exitErr.ExitCode())
}

func TestManagedStartCanceled(t *testing.T) {
	fake := useFakeManager(t)
	ctx, cancel := context.WithCancel(t.Context())
	done := make(chan error, 1)
	go func() {
		p, err := StartNDSudoProcess(ctx, ProcessOptions{}, "command")
		assert.Nil(t, p)
		done <- err
	}()
	req := fake.Accept(t)
	cancel()
	require.ErrorIs(t, <-done, context.Canceled)

	// nd-manager may be about to start the command, so it has to know, and no second one may run beside it.
	req.WaitStop(t)
	start := func() error {
		_, err := StartNDSudoProcess(t.Context(), ProcessOptions{}, "command")
		return err
	}
	require.ErrorIs(t, start(), ErrPreviousRunNotExited)
	req.Started()
	time.Sleep(20 * time.Millisecond)
	require.ErrorIs(t, start(), ErrPreviousRunNotExited)
	req.Exited(syscall.WaitStatus(syscall.SIGTERM))
	require.Eventually(t, func() bool { return !hasUnreaped(commandKey(ndsudoProgram, []string{"command"})) },
		3*time.Second, time.Millisecond)
	fake.Serve(nil)
	var refused *ndmanager.RefusedError
	require.ErrorAs(t, start(), &refused)
}

// The caller learns that nothing is left, if nd-manager says so soon enough.
func TestManagedStartCanceledWaitsForTheExit(t *testing.T) {
	fake := useFakeManager(t)
	ctx, cancel := context.WithCancel(t.Context())
	var exited atomic.Bool
	go func() {
		req := fake.Accept(t)
		cancel()
		req.WaitStop(t)
		time.Sleep(ndsudoExitWait / 3)
		exited.Store(true)
		req.Exited(0) // the fake need not answer first: any end of the status is an end
		req.Close()
	}()
	_, err := StartNDSudoProcess(ctx, ProcessOptions{}, "command")
	require.ErrorIs(t, err, context.Canceled)
	assert.True(t, exited.Load(), "returned while the command may still run")
	assert.False(t, hasUnreaped(commandKey(ndsudoProgram, []string{"command"})))
}

// Cancellation at any moment ends the command and never blocks or leaks.
func TestManagedCancellationRace(t *testing.T) {
	serveNDSudo(t, "/bin/sh")
	var wg sync.WaitGroup
	for i := range 60 {
		wg.Go(func() {
			ctx, cancel := context.WithTimeout(t.Context(), time.Duration(i)*200*time.Microsecond)
			defer cancel()
			p, err := StartNDSudoProcess(ctx, ProcessOptions{}, "-c", "sleep 0.005; exit 3", strconv.Itoa(i))
			if err != nil {
				assert.ErrorIs(t, err, context.DeadlineExceeded)
				return
			}
			go func() { _ = p.Close() }()
			var exitErr ExitError
			assert.ErrorAs(t, p.Wait(), &exitErr)
		})
	}
	wg.Wait()
}

func TestManagedSupervised(t *testing.T) {
	for name, tc := range map[string]struct {
		script      string
		unavailable bool // permits unprivileged collection
		released    bool
	}{
		"refused":       {script: "printf 'NDSUP1 refused privilege\\n' >&4\nexit 126\n", unavailable: true, released: true},
		"unsafe":        {script: "printf 'NDSUP1 refused unsafe\\n' >&4\nexit 126\n", released: true},
		"payload fails": {script: "printf 'NDSUP1 failed\\nNDSUP1 cleaned 32512\\n' >&4\nexit 127\n", released: true},
		"wrong exit":    {script: "printf 'NDSUP1 refused missing\\n' >&4\nexit 0\n"},
		"silent":        {script: "exit 126\n"},
	} {
		t.Run(name, func(t *testing.T) {
			serveNDSudo(t, fakeSupervisedHelper(t, tc.script))
			a := NewAcquisition(t.TempDir(), "job")

			p, err := a.StartNDSudo(t.Context(), ProcessOptions{}, "tegrastats")

			require.Error(t, err)
			require.Nil(t, p)
			assert.Equal(t, tc.unavailable, errors.Is(err, ErrSupervisedUnavailable))
			requireLease(t, a, tc.released)
		})
	}
}

func requireLease(t *testing.T, a *Acquisition, released bool) {
	t.Helper()
	lease, err := a.acquire()
	if !released {
		require.ErrorIs(t, err, ErrAcquisitionBusy)
		return
	}
	require.NoError(t, err)
	lease.release()
}

// The control pipe stops the supervisor. A signal could end in SIGKILL, which would leave the cleanup unproven.
const supervisedScript = `trap 'echo signaled >&2' TERM
[ "$*" = tegrastats ] || exit 9
echo sample
printf 'NDSUP1 started\n' >&4
read ignored <&3
printf 'NDSUP1 cleaned 9\n' >&4
exit 137
`

func TestManagedSupervisedLifecycle(t *testing.T) {
	serveNDSudo(t, fakeSupervisedHelper(t, supervisedScript))
	stdout, w, err := os.Pipe()
	require.NoError(t, err)
	defer stdout.Close()
	stderr, err := os.CreateTemp(t.TempDir(), "")
	require.NoError(t, err)
	defer stderr.Close()
	a := NewAcquisition(t.TempDir(), "job")
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()

	p, err := a.StartNDSudo(ctx, ProcessOptions{Stdout: w, Stderr: stderr}, "tegrastats")
	require.NoError(t, err)
	require.NoError(t, w.Close())
	line, err := bufio.NewReader(stdout).ReadString('\n')
	require.NoError(t, err)
	assert.Equal(t, "sample\n", line)
	requireLease(t, a, false)

	cancel()
	var exitErr ExitError
	require.ErrorAs(t, p.Wait(), &exitErr)
	require.NotErrorIs(t, p.Wait(), ErrSupervisedNotDrained)
	assert.Equal(t, 137, exitErr.ExitCode())
	requireLease(t, a, true)
	data, err := os.ReadFile(stderr.Name())
	require.NoError(t, err)
	assert.Empty(t, string(data))
}

func TestManagedSupervisedRefusedByTheManager(t *testing.T) {
	useFakeManager(t).Serve(nil)
	a := NewAcquisition(t.TempDir(), "job")
	p, err := a.StartNDSudo(t.Context(), ProcessOptions{}, "tegrastats")
	var refused *ndmanager.RefusedError
	require.ErrorAs(t, err, &refused)
	require.Nil(t, p)
	require.NotErrorIs(t, err, ErrSupervisedUnavailable, "permits unprivileged collection")
	require.NotErrorIs(t, err, ErrSupervisedNotDrained)
	requireLease(t, a, true)
}

func TestManagedSupervisedManagerDies(t *testing.T) {
	for name, started := range map[string]bool{"before the start": false, "while it runs": true} {
		t.Run(name, func(t *testing.T) {
			fake := useFakeManager(t)
			a := NewAcquisition(t.TempDir(), "job")
			type result struct {
				p   *Process
				err error
			}
			done := make(chan result, 1)
			go func() {
				p, err := a.StartNDSudo(context.Background(), ProcessOptions{}, "tegrastats")
				done <- result{p, err}
			}()
			req := fake.Accept(t)
			require.Len(t, req.Files, 5)
			var err error
			if started {
				req.Started()
				_, _ = req.Files[4].WriteString("NDSUP1 started\n")
				r := <-done
				require.NoError(t, r.err)
				req.Close()
				err = r.p.Wait()
			} else {
				req.Close()
				r := <-done
				require.Nil(t, r.p)
				err = r.err
			}
			// Only a payload that ran can still be there.
			require.ErrorIs(t, err, ndmanager.ErrGone)
			assert.Equal(t, started, errors.Is(err, ErrSupervisedNotDrained))
			requireLease(t, a, !started)
		})
	}
}

func TestManagedSupervisedStartCanceled(t *testing.T) {
	fake := useFakeManager(t)
	a := NewAcquisition(t.TempDir(), "job")
	ctx, cancel := context.WithTimeout(t.Context(), 100*time.Millisecond)
	defer cancel()
	_, err := a.StartNDSudo(ctx, ProcessOptions{}, "tegrastats")
	require.ErrorIs(t, err, context.DeadlineExceeded)
	requireLease(t, a, false)

	// The control pipe is closed, so a supervisor that starts now cleans up at once and proves it.
	req := fake.Accept(t)
	n, _ := req.Files[3].Read(make([]byte, 1))
	assert.Zero(t, n)
	req.Started()
	_, _ = req.Files[4].WriteString("NDSUP1 started\nNDSUP1 cleaned 9\n")
	_ = req.Files[4].Close()
	req.Exited(137 << 8)
	waitLease(t, a)
}

func waitLease(t *testing.T, a *Acquisition) {
	t.Helper()
	require.Eventually(t, func() bool {
		lease, err := a.acquire()
		if err != nil {
			return false
		}
		lease.release()
		return true
	}, 3*time.Second, 5*time.Millisecond)
}

// The job is free again as soon as nd-manager says that nothing runs, however late, and not before.
func TestManagedSupervisedLateAnswer(t *testing.T) {
	for name, tc := range map[string]struct {
		answer func(*ndmanagertest.Request)
		kept   bool
	}{
		"refused": {answer: func(r *ndmanagertest.Request) { r.Refused("busy") }},
		"stopped before it did anything": {answer: func(r *ndmanagertest.Request) {
			r.Started()
			_ = r.Files[4].Close()
			r.Exited(syscall.WaitStatus(syscall.SIGTERM))
		}},
		"cleaned up": {answer: func(r *ndmanagertest.Request) {
			r.Started()
			_, _ = r.Files[4].WriteString("NDSUP1 started\nNDSUP1 cleaned 9\n")
			_ = r.Files[4].Close()
			r.Exited(137 << 8)
		}},
		"manager dies": {answer: (*ndmanagertest.Request).Close},
		"payload left": {kept: true, answer: func(r *ndmanagertest.Request) {
			r.Started()
			_, _ = r.Files[4].WriteString("NDSUP1 started\n")
			_ = r.Files[4].Close()
			r.Exited(syscall.WaitStatus(syscall.SIGKILL))
		}},
		"unintelligible": {kept: true, answer: func(r *ndmanagertest.Request) { r.Send("?\n"); r.Close() }},
	} {
		t.Run(name, func(t *testing.T) {
			ndmanagertest.CheckLeaks(t)
			fake, client := ndmanagertest.New(t, ndsudoProgram)
			client.SetAnswerTimeoutForTests(100 * time.Millisecond)
			t.Cleanup(SetManagerForTests(client))
			a := NewAcquisition(t.TempDir(), "job")
			ctx, cancel := context.WithTimeout(t.Context(), 200*time.Millisecond)
			defer cancel()
			_, err := a.StartNDSudo(ctx, ProcessOptions{}, "tegrastats")
			require.ErrorIs(t, err, context.DeadlineExceeded)
			req := fake.Accept(t)
			req.WaitStop(t)
			time.Sleep(50 * time.Millisecond)
			requireLease(t, a, false)

			tc.answer(req)

			if !tc.kept {
				waitLease(t, a)
				return
			}
			time.Sleep(100 * time.Millisecond)
			requireLease(t, a, false)
		})
	}
}

// nd-manager drops a request without a word when it has nowhere to report to.
func TestManagedSupervisedRequestDropped(t *testing.T) {
	fake := useFakeManager(t)
	a := NewAcquisition(t.TempDir(), "job")
	go func() { fake.Accept(t).Close() }()
	_, err := a.StartNDSudo(t.Context(), ProcessOptions{}, "tegrastats")
	require.ErrorIs(t, err, ndmanager.ErrGone)
	requireLease(t, a, true)
}

// Every entry point, canceled at any moment, leaves nothing behind.
func TestManagedStress(t *testing.T) {
	serveNDSudo(t, "/bin/sh")
	var wg sync.WaitGroup
	for i := range 40 {
		wg.Go(func() {
			for j := range 15 {
				func() {
					limit := time.Duration(i*j)*150*time.Microsecond + time.Microsecond
					ctx, cancel := context.WithTimeout(t.Context(), limit)
					defer cancel()
					switch j % 3 {
					case 0:
						_, _ = RunNDSudo(nil, limit, "-c", "sleep 0.01; exit 3")
					case 1:
						_, _ = RunManaged(ctx, nil, time.Second, ndsudoProgram, "-c", "echo x; sleep 0.01")
					case 2:
						if p, err := StartManagedProcess(ctx, ProcessOptions{}, ndsudoProgram, "-c", "sleep 0.01"); err == nil {
							go func() { _ = p.Close() }()
							_ = p.Wait()
						}
					}
				}()
			}
		})
	}
	wg.Wait()
	require.Eventually(t, func() bool {
		ndsudoUnreaped.mu.Lock()
		defer ndsudoUnreaped.mu.Unlock()
		return len(ndsudoUnreaped.runs) == 0
	}, 5*time.Second, 10*time.Millisecond, "a command line stays refused")
}

// Callers time out reads of the output with a deadline, which needs a non-blocking pipe.
func TestManagedStartKeepsReadDeadlines(t *testing.T) {
	serveNDSudo(t, "/bin/sh")
	r, w, err := os.Pipe()
	require.NoError(t, err)
	defer r.Close()
	p, err := StartNDSudoProcess(t.Context(), ProcessOptions{Stdout: w}, "-c", "exec sleep 100")
	require.NoError(t, err)
	require.NoError(t, w.Close())
	require.NoError(t, r.SetReadDeadline(time.Now().Add(50*time.Millisecond)))
	_, err = r.Read(make([]byte, 1))
	require.ErrorIs(t, err, os.ErrDeadlineExceeded)
	_ = p.Close()
}
