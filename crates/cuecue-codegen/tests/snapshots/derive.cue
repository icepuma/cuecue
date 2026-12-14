// A user account.
#User: {
	// Login name,
	// lower case.
	userName:  string & =~"^[a-z]+$"
	age:       uint8 & >=13 & <=150
	email?:    null | string
	tags?:     *[] | [...string]
	nickname?: null | string
	role:      #Role
	scores:    {[string]: float64}
	type:      string & =~"^(?s:.)$"
	level?:    *3 | int32
	lang:      *"en" | string & (!="")
}

#Role: "admin" | "power_user" | "guest"

// Externally tagged.
#Shape: "Empty" | {
	Circle: {
		radius: float64
		...
	}
} | {Rect: [float64, float64]} | {Named: string}

#Event: {
	type: "Start"
	...
} | {
	type: "Click"
	x:    int32
	y:    int32
	...
} | {
	type: "Key"
	code: uint16
}

#KeyData: {
	code: uint16
}

#Msg: {
	t: "Ping"
} | {
	t: "Text"
	c: string
} | {
	t: "Move"
	c: {
		dx: int8
	}
}

#Num: null | int64 | [int32, int32] | {
	v: bool
	...
}

#Point: [int32, int32]

#Marker: null

// A recursive generic tree.
#Tree_int32: {
	value:    int32
	children: [...#Tree_int32]
	next?:    null | #Tree_int32
	...
}

#Page_User: {
	items: [...#User]
	total: uint64
	...
}

#Doc: {
	id:      #Id
	created: string
	title:   string
	...
}

#Base: {
	id:      #Id
	created: string
}

#Id: uint64

#Labels: {
	name:           string
	[!~"^(name)$"]: uint32
	...
}

#Config: {
	port?:  *8080 | uint16
	host?:  *"localhost" | string
	debug?: null | bool
}

#widget: {
	kind:       "widget"
	type:       [uint8, string]
	grid:       [[int16, int16], [int16, int16]]
	big:        int128
	small:      int64
	any_number: number
	anything:   _
	unit:       null
	...
}
