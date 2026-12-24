// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"bytes"
	"encoding/binary"
	"os"
	"path/filepath"
	"testing"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

func TestIPPRequest_encode(t *testing.T) {
	request := ippRequest{
		operation: ippOpGetJobs,
		attributes: []ippRequestAttribute{
			{
				tag:    ippTagKeyword,
				name:   "requested-attributes",
				values: []string{"job-id", "job-state"},
			},
		},
	}

	want := "\x02\x00" + "\x00\x0a" + "\x00\x00\x00\x01" +
		"\x01" +
		"\x47\x00\x12attributes-charset\x00\x05utf-8" +
		"\x48\x00\x1battributes-natural-language\x00\x02en" +
		"\x44\x00\x14requested-attributes\x00\x06job-id" +
		"\x44\x00\x00\x00\x09job-state" +
		"\x03"
	assert.Equal(t, []byte(want), request.encode())
}

// recorder keeps what a response has.
type recorder struct {
	groups []recordedGroup
}

type recordedGroup struct {
	tag        byte
	attributes []string
}

func (r *recorder) startGroup(tag byte) {
	r.groups = append(r.groups, recordedGroup{
		tag: tag,
	})
}

func (r *recorder) attribute(attr ippAttribute) {
	group := &r.groups[len(r.groups)-1]
	group.attributes = append(group.attributes, string(attr.name)+"="+string(attr.value))
}

func TestDecodeIPPResponse(t *testing.T) {
	const okHeader = "\x02\x00\x00\x00\x00\x00\x00\x01"

	tests := map[string]struct {
		data       string
		wantGroups []recordedGroup
		wantErr    string
	}{
		"empty response": {
			wantErr: "ends too early",
		},
		"short header": {
			data:    okHeader[:7],
			wantErr: "ends too early",
		},
		"unknown version": {
			data:    "HTTP/1.1",
			wantErr: "unknown IPP version 72.84",
		},
		"error status": {
			data:    "\x02\x00\x04\x01\x00\x00\x00\x01\x03",
			wantErr: "IPP status 0x0401",
		},
		"no attributes": {
			data: okHeader + "\x03",
		},
		"informational status and data after the end": {
			data: "\x01\x01\x00\x01\x00\x00\x00\x01\x03data",
		},
		"groups of one kind": {
			data: okHeader + "\x01\x04\x42\x00\x01a\x00\x01b\x04\x42\x00\x01a\x00\x00\x03",
			wantGroups: []recordedGroup{
				{tag: 1},
				{tag: 4, attributes: []string{"a=b"}},
				{tag: 4, attributes: []string{"a="}},
			},
		},
		"only the first of several values": {
			data: okHeader + "\x04\x44\x00\x01a\x00\x01b\x44\x00\x00\x00\x01c\x03",
			wantGroups: []recordedGroup{
				{tag: 4, attributes: []string{"a=b"}},
			},
		},
		"the members of a collection are not attributes": {
			data: okHeader + "\x04\x34\x00\x01a\x00\x00\x4a\x00\x00\x00\x01b\x21\x00\x00\x00\x04\x00\x00\x00\x01" +
				"\x37\x00\x00\x00\x00\x42\x00\x01c\x00\x01d\x03",
			wantGroups: []recordedGroup{
				{tag: 4, attributes: []string{"a=", "c=d"}},
			},
		},
		"no end": {
			data:    okHeader + "\x04\x42\x00\x01a\x00\x01b",
			wantErr: "ends too early",
			wantGroups: []recordedGroup{
				{tag: 4, attributes: []string{"a=b"}},
			},
		},
		"attribute outside of a group": {
			data:    okHeader + "\x42\x00\x01a\x00\x01b\x03",
			wantErr: "outside of a group",
		},
		"name longer than the data": {
			data:       okHeader + "\x04\x42\xff\xffa\x00\x01b\x03",
			wantErr:    "ends too early",
			wantGroups: []recordedGroup{{tag: 4}},
		},
		"value longer than the data": {
			data:       okHeader + "\x04\x42\x00\x01a\x00\x09b\x03",
			wantErr:    "ends too early",
			wantGroups: []recordedGroup{{tag: 4}},
		},
		"half a length": {
			data:       okHeader + "\x04\x42\x00",
			wantErr:    "ends too early",
			wantGroups: []recordedGroup{{tag: 4}},
		},
	}

	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			var r recorder
			err := decodeIPPResponse([]byte(test.data), &r)
			if test.wantErr != "" {
				require.ErrorContains(t, err, test.wantErr)
			} else {
				require.NoError(t, err)
			}
			assert.Equal(t, test.wantGroups, r.groups)
		})
	}
}

func TestIPPAttribute_WrongTypes(t *testing.T) {
	assert.Zero(t, ippAttribute{
		tag:   ippTagKeyword,
		value: []byte("a"),
	}.text(ippTagName))
	assert.Zero(t, ippAttribute{
		tag:   ippTagInteger,
		value: []byte{0, 0, 0, 1},
	}.integer(ippTagEnum))
	assert.Zero(t, ippAttribute{
		tag:   ippTagEnum,
		value: []byte{1},
	}.integer(ippTagEnum))
	assert.False(t, ippAttribute{
		tag:   ippTagBoolean,
		value: []byte{1, 1},
	}.boolean())
	assert.False(t, ippAttribute{
		tag:   ippTagInteger,
		value: []byte{1},
	}.boolean())
}

// A server can send anything. A response must not cause a panic, and the counts must agree with each other.
func FuzzResponses(f *testing.F) {
	responses, err := filepath.Glob("testdata/*.ipp")
	require.NoError(f, err)
	require.NotEmpty(f, responses)
	for _, path := range responses {
		data, err := os.ReadFile(path)
		require.NoError(f, err)
		f.Add(data)
		f.Add(data[:len(data)/2])
		f.Add(bytes.ReplaceAll(data, []byte{0, 4}, []byte{0xff, 0xff}))
	}
	f.Add(binary.BigEndian.AppendUint64(nil, 0x0200_0000_0000_0001))

	f.Fuzz(func(t *testing.T, data []byte) {
		state := &serverState{
			jobsByDestination: make(map[string]*jobCounts),
		}
		destinations := destinationReader{
			state: state,
		}
		_ = decodeIPPResponse(data, &destinations)
		destinations.finish()
		jobs := jobReader{
			state: state,
		}
		_ = decodeIPPResponse(data, &jobs)
		jobs.finish()

		counts := state.destinations
		assert.LessOrEqual(t, counts.idle+counts.printing+counts.stopped, counts.total)
		assert.LessOrEqual(t, counts.accepting, counts.total)
		assert.LessOrEqual(t, counts.shared, counts.total)

		var sum jobCounts
		for _, jobs := range state.jobsByDestination {
			for total, group := range map[*jobGroup]jobGroup{
				&sum.pending:    jobs.pending,
				&sum.held:       jobs.held,
				&sum.processing: jobs.processing,
			} {
				total.number += group.number
				total.kilobytes += group.kilobytes
			}
		}
		assert.Equal(t, state.jobs, sum)
	})
}
