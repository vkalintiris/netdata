// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"encoding/binary"
	"errors"
	"fmt"
)

// The part of the Internet Printing Protocol (RFC 8010, RFC 8011) that the collector needs.

const (
	ippOpGetJobs         uint16 = 0x000a
	ippOpCupsGetPrinters uint16 = 0x4002 // https://www.cups.org/doc/spec-ipp.html#CUPS_GET_PRINTERS
)

const (
	ippStatusLastSuccess uint16 = 0x00ff
	ippStatusNotFound    uint16 = 0x0406
)

const (
	ippTagOperation byte = 0x01
	ippTagEnd       byte = 0x03

	// Smaller tags start a group of attributes, and the others are the type of a value.
	ippFirstValueTag byte = 0x10

	ippTagInteger  byte = 0x21
	ippTagBoolean  byte = 0x22
	ippTagEnum     byte = 0x23
	ippTagName     byte = 0x42
	ippTagKeyword  byte = 0x44
	ippTagURI      byte = 0x45
	ippTagCharset  byte = 0x47
	ippTagLanguage byte = 0x48
)

const ippHeaderSize = 8

type ippRequest struct {
	operation  uint16
	attributes []ippRequestAttribute
}

type ippRequestAttribute struct {
	tag    byte
	name   string
	values []string
}

// encode returns the request as libcups sends it: IPP 2.0, with only operation attributes.
func (r ippRequest) encode() []byte {
	buf := []byte{2, 0}
	buf = binary.BigEndian.AppendUint16(buf, r.operation)
	buf = binary.BigEndian.AppendUint32(buf, 1) // The request ID. A connection has one request at a time.

	buf = append(buf, ippTagOperation)
	buf = appendIPPAttribute(buf, ippTagCharset, "attributes-charset", "utf-8")
	buf = appendIPPAttribute(buf, ippTagLanguage, "attributes-natural-language", "en")
	for _, attr := range r.attributes {
		buf = appendIPPAttribute(buf, attr.tag, attr.name, attr.values...)
	}
	return append(buf, ippTagEnd)
}

func appendIPPAttribute(buf []byte, tag byte, name string, values ...string) []byte {
	for _, value := range values {
		buf = append(buf, tag)
		buf = appendIPPString(buf, name)
		buf = appendIPPString(buf, value)
		name = "" // An attribute without a name is one more value of the attribute before it.
	}
	return buf
}

func appendIPPString(buf []byte, s string) []byte {
	buf = binary.BigEndian.AppendUint16(buf, uint16(len(s)))
	return append(buf, s...)
}

// ippVisitor gets the content of a response in its order.
type ippVisitor interface {
	// startGroup tells that the next attributes belong to a new group.
	startGroup(tag byte)
	attribute(attr ippAttribute)
}

// ippAttribute is the first value of an attribute. The visitor must not keep the slices.
type ippAttribute struct {
	tag   byte
	name  []byte
	value []byte
}

// The methods return the zero value if the attribute has another type.

func (a ippAttribute) text(tag byte) string {
	if a.tag != tag {
		return ""
	}
	return string(a.value)
}

func (a ippAttribute) integer(tag byte) int32 {
	if a.tag != tag || len(a.value) != 4 {
		return 0
	}
	return int32(binary.BigEndian.Uint32(a.value))
}

func (a ippAttribute) boolean() bool {
	return a.tag == ippTagBoolean && len(a.value) == 1 && a.value[0] != 0
}

// ippStatusError is a request that the server understood, but did not do.
type ippStatusError uint16

func (e ippStatusError) Error() string {
	return fmt.Sprintf("the server answered with the IPP status 0x%04x", uint16(e))
}

var errIPPTruncated = errors.New("the IPP response ends too early")

// decodeIPPResponse passes the content of a response to the visitor. It fails if the server did not do the request. If it
// fails, the visitor may have got a part of the content.
func decodeIPPResponse(data []byte, visitor ippVisitor) error {
	if len(data) < ippHeaderSize {
		return errIPPTruncated
	}
	if major := data[0]; major != 1 && major != 2 {
		return fmt.Errorf("the response has the unknown IPP version %d.%d", major, data[1])
	}
	if status := binary.BigEndian.Uint16(data[2:]); status > ippStatusLastSuccess {
		return ippStatusError(status)
	}

	data = data[ippHeaderSize:]
	inGroup := false
	for len(data) > 0 {
		tag := data[0]
		data = data[1:]

		if tag == ippTagEnd {
			return nil
		}
		if tag < ippFirstValueTag {
			inGroup = true
			visitor.startGroup(tag)
			continue
		}
		if !inGroup {
			return errors.New("the IPP response has an attribute outside of a group")
		}

		var name, value []byte
		var ok bool
		if name, data, ok = cutIPPString(data); !ok {
			return errIPPTruncated
		}
		if value, data, ok = cutIPPString(data); !ok {
			return errIPPTruncated
		}
		// Without a name, it is one more value, or belongs to a collection. The collector needs neither.
		if len(name) > 0 {
			visitor.attribute(ippAttribute{
				tag:   tag,
				name:  name,
				value: value,
			})
		}
	}
	return errIPPTruncated
}

func cutIPPString(data []byte) (s, rest []byte, ok bool) {
	if len(data) < 2 {
		return nil, nil, false
	}
	size := int(binary.BigEndian.Uint16(data))
	data = data[2:]
	if len(data) < size {
		return nil, nil, false
	}
	return data[:size], data[size:], true
}
