// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
)

// askedAt simulates a server that gets a collection every 10 seconds, and returns the seconds when it got a request.
// processAt returns the process at a time, with the PID 0 if there is none.
func askedAt(duration time.Duration, socketPath string, processAt func(second int, lastRequest int) scheduler) []int {
	start := time.Unix(1_000_000, 0)
	var asked []int
	var process scheduler
	idle := idleServer{
		find: func(int) []scheduler {
			if process.pid == 0 {
				return nil
			}
			return []scheduler{process}
		},
		isListening: func(string) bool { return true },
	}
	last := 0
	for second := 0; second < int(duration.Seconds()); second += 10 {
		now := start.Add(time.Duration(second) * time.Second)
		process = processAt(second, last)
		if idle.next(now) != askNow {
			continue
		}
		asked = append(asked, second)
		last = second
		if process.pid == 0 {
			process.pid = 1000 + second // The request starts it.
			process.exitsWhenIdle = true
		}
		idle.answered(now, socketPath, false)
	}
	return asked
}

func TestIdleServer(t *testing.T) {
	const socket = "/run/cups/cups.sock"
	onDemand := scheduler{
		pid:           1,
		exitsWhenIdle: true,
	}

	t.Run("exits when idle", func(t *testing.T) {
		asked := askedAt(24*time.Hour, socket, func(second, lastRequest int) scheduler {
			if second-lastRequest > 91 || second > 100 {
				return scheduler{}
			}
			return onDemand
		})
		assert.Equal(t, []int{0}, asked, "it must stay asleep")
	})
	t.Run("another client starts it", func(t *testing.T) {
		asked := askedAt(10*time.Minute, socket, func(second, _ int) scheduler {
			switch {
			case second <= 60:
				return onDemand
			case second >= 300 && second <= 370:
				return scheduler{
					pid:           2,
					exitsWhenIdle: true,
				}
			default:
				return scheduler{}
			}
		})
		assert.Equal(t, []int{0, 300}, asked)
	})
	t.Run("stays although it is idle", func(t *testing.T) {
		asked := askedAt(2*time.Hour, socket, func(int, int) scheduler { return onDemand })
		assert.Equal(t, []int{0, 100, 110, 120}, asked[:4])
		pauses := 0
		for i := 1; i < len(asked); i++ {
			if asked[i]-asked[i-1] > 10 {
				pauses++
				assert.LessOrEqual(t, asked[i]-asked[i-1], 100)
			}
		}
		assert.Equal(t, 2, pauses, "one at the start, and one each hour")
	})

	always := func(process scheduler) func(int, int) scheduler {
		return func(int, int) scheduler { return process }
	}
	t.Run("runs always", func(t *testing.T) {
		assert.Len(t, askedAt(time.Hour, socket, always(scheduler{
			pid: 1,
		})), 360)
	})
	t.Run("on the network", func(t *testing.T) {
		assert.Len(t, askedAt(time.Hour, "", always(onDemand)), 360)
	})

	// Each case has an answer at 0 seconds, and then one look at the server.
	visible := func(processes ...scheduler) func(int) []scheduler {
		return func(int) []scheduler { return processes }
	}
	tests := map[string]struct {
		before, after          func(int) []scheduler
		notListening, isClosed bool
		isBusy                 bool
		elapsed                time.Duration
		want                   nextStep
	}{
		"idle": {
			before: visible(onDemand),
			after:  visible(onDemand),
			want:   holdAnswer,
		},
		"active jobs": {
			before: visible(onDemand),
			after:  visible(onDemand),
			isBusy: true,
		},
		"not visible": {
			before: visible(),
			after:  visible(),
		},
		"two of them": {
			before: visible(onDemand, scheduler{
				pid: 2,
			}),
			after: visible(onDemand),
		},
		"a second one starts": {
			before: visible(onDemand),
			after: visible(onDemand, scheduler{
				pid: 2,
			}),
		},
		"a socket that the kernel does not have": {
			before:       visible(onDemand),
			after:        visible(),
			notListening: true,
			elapsed:      time.Hour,
		},
		"exits by itself": {
			before:  visible(onDemand),
			after:   visible(),
			elapsed: time.Minute,
			want:    holdAnswer,
		},
		"stopped with its socket": {
			before:   visible(onDemand),
			after:    visible(),
			isClosed: true,
			elapsed:  time.Minute,
		},
		"stopped without its socket": {
			before:  visible(onDemand),
			after:   visible(),
			elapsed: 10 * time.Second,
			want:    reportEnd,
		},
		"stopped without its socket, with active jobs": {
			before:  visible(onDemand),
			after:   visible(),
			isBusy:  true,
			elapsed: time.Minute,
			want:    reportEnd,
		},
	}
	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			isListening := !test.notListening
			idle := idleServer{
				find:        test.before,
				isListening: func(string) bool { return isListening },
			}
			now := time.Now()
			idle.answered(now, socket, test.isBusy)
			idle.find = test.after
			isListening = isListening && !test.isClosed
			assert.Equal(t, test.want, idle.next(now.Add(test.elapsed)))
			if test.want == reportEnd {
				assert.Equal(t, reportEnd, idle.next(now.Add(time.Hour)), "later, it still did not exit by itself")
			}
		})
	}
}
