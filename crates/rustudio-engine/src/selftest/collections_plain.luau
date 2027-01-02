-- CollectionService's collections done plainly: every change is offered to
-- every collection, and every frame and every destroyed instance works each
-- of them out again from its whole tree. collections.rs runs it beside the
-- engine's (domains/services_collections.rs) and compares what is told.
local rs = ...
local M = {}
local function fail(msg) error(msg, 0) end

local col_handles = setmetatable({}, { __mode = "k" })
local col_list = {}
local col_order = {}
local col_next_id = 0
local col_callbacks = { OnAdded = true, OnRemoved = true, OnChanged = true, OnItemAdded = true, OnItemRemoved = true }

-- (`first`: a new collection's members in tree order, as its first OnAdded
-- calls come, as recorded in Studio: "after assigning OnAdded(A) OnAdded(B)")
local function col_compute(entry, first)
	local order = rs.query_eval(entry.root, entry.query, first)
	local members = {}
	for _, inst in order do
		members[inst] = true
	end
	return members, order
end

local function col_refresh_entry(entry)
	-- A frame refresh must not pull later additions ahead of the queued
	-- initial snapshot or deliver them twice before its first callback.
	if entry.dead or entry.initializing then return end
	if rs.is_destroyed(entry.root) then
		entry.dead = true
		entry.members = {}
		entry.order = {}
		col_list[entry.id] = nil
		return
	end
	local next_m, next_order = col_compute(entry)
	local prev_m = entry.members
	local prev_order = entry.order
	local added, removed = {}, {}
	local kept_order = {}
	for _, inst in prev_order do
		if next_m[inst] then
			table.insert(kept_order, inst)
		else
			table.insert(removed, inst)
		end
	end
	for _, inst in next_order do
		if not prev_m[inst] then
			table.insert(added, inst)
			table.insert(kept_order, inst)
		end
	end
	entry.members = next_m
	entry.order = kept_order
	local cbs = entry.cbs
	if cbs.OnRemoved then
		for _, inst in removed do task.spawn(cbs.OnRemoved, inst) end
	end
	if cbs.OnAdded then
		for _, inst in added do task.spawn(cbs.OnAdded, inst) end
	end
end

-- One instance's membership, as an event about it finds it (the rest waits
-- for col_refresh_entry).
local function col_refresh_one(entry, inst)
	if entry.dead or entry.initializing or rs.is_destroyed(entry.root) then return end
	local now = inst:IsDescendantOf(entry.root) and rs.query_matches(entry.root, entry.query, inst)
	local was = entry.members[inst] == true
	if now == was then return end
	local cbs = entry.cbs
	if now then
		entry.members[inst] = true
		table.insert(entry.order, inst)
		if cbs.OnAdded then task.spawn(cbs.OnAdded, inst) end
	else
		entry.members[inst] = nil
		local at = table.find(entry.order, inst)
		if at then table.remove(entry.order, at) end
		if cbs.OnRemoved then task.spawn(cbs.OnRemoved, inst) end
	end
end

function M.collections_hook(kind, id, inst, extra, parent, later_tag)
	if kind == "first_added" then
		local entry = col_list[id]
		if not entry or entry.dead then return end
		entry.initializing = nil
		local cb = entry.cbs.OnAdded
		if cb then
			for _, m in table.clone(entry.order) do
				if not entry.dead and entry.members[m] and rs.query_matches(entry.root, entry.query, m) then
					task.spawn(cb, m)
				end
			end
		end
		return
	elseif kind == "destroyed" then
		local gone = col_handles[id]
		col_handles[id] = nil
		if gone and gone.cb then
			for _, m in gone.list do
				task.spawn(gone.cb, m)
			end
		end
		return
	elseif kind == "destroy" then
		local alive = 0
		for _, cid in col_order do
			local entry = col_list[cid]
			if entry and not entry.dead then
				if entry.root == inst or rs.is_destroyed(entry.root) then
					entry.dead = true
					entry.members = {}
					entry.order = {}
					col_list[cid] = nil
				else
					col_refresh_entry(entry)
					if not entry.dead then alive += 1 end
				end
			end
		end
		if alive == 0 then rs.mark_collections(false) end
		return
	end
	local alive = 0
	for _, cid in col_order do
		local entry = col_list[cid]
		if entry and not entry.dead then
			-- Ignore changes made outside this collection. An exit can
			-- remove old members, but never counts as an in-scope write.
			local inside = parent and (parent == entry.root or parent:IsDescendantOf(entry.root))
			if not inside and (kind ~= "move" or inst:IsDescendantOf(entry.root)) then
				alive += 1
				continue
			end
			-- The event's own instance joins or leaves first, its OnChanged
			-- follows, then whatever else changed (as recorded in Studio:
			-- "two added OnAdded(E) OnChanged(E,string:Parent) OnAdded(F)
			-- OnChanged(F,string:Parent)").
			-- (a write's hook, heard ahead of the instance's own Changed, leaves
			-- a move made since to that move's hook, as recorded in Studio:
			-- "write then out A1.Changed(Name) OnRemoved(A1)")
			local moved = (kind == "prop" or kind == "attr") and inst.Parent ~= parent
			-- (a move with a tag change queued after it leaves the instance to
			-- that tag's hook: run_collection_hook)
			if not moved and not later_tag then col_refresh_one(entry, inst) end
			if not entry.dead then
				if inside and (kind == "move" or kind == "prop") and entry.cbs.OnChanged and extra ~= nil then
					if entry.members[inst] and inst:IsDescendantOf(entry.root) and rs.query_matches(entry.root, entry.query, inst) then
						task.spawn(entry.cbs.OnChanged, inst, extra)
					end
				end
			end
			-- Then the event's subtree, each node as the event finds it: the
			-- rest of the collection waits for its own events (as recorded in
			-- Studio: "add tag deferred 3", a tag added after a task.defer
			-- isn't counted in it). A write or tag reaches
			-- descendants only through a combinator.
			if kind == "move" or kind == "destroy" or string.find(entry.query, "[%s>]") then
				for _, d in inst:GetDescendants() do
					if entry.dead then break end
					col_refresh_one(entry, d)
				end
			end
			if not entry.dead then
				alive += 1
			end
		end
	end
	if alive == 0 then rs.mark_collections(false) end
end

function M.collections_step()
	local alive = 0
	for _, cid in col_order do
		local entry = col_list[cid]
		if entry and not entry.dead then
			col_refresh_entry(entry)
			if not entry.dead then alive += 1 end
		end
	end
	if alive == 0 then
		rs.mark_collections(false)
	end
end

local function col_self(name, ...)
	local h = (...)
	local entry = col_handles[h]
	if entry then return entry end
	if select("#", ...) == 0 then
		error("missing argument #1 to '" .. name .. "' (CollectionHandle expected)", 3)
	end
	error("invalid argument #1 to '" .. name .. "' (CollectionHandle expected, got " .. typeof(h) .. ")", 3)
end

local col_methods = {
	GetCount = function(...)
		local entry = col_self("GetCount", ...)
		if entry.dead then fail("Collection does not exist") end
		local n = 0
		for _, inst in entry.order do
			if entry.members[inst] and rs.query_matches(entry.root, entry.query, inst) then
				n += 1
			end
		end
		return n
	end,
	Destroy = function(...)
		local entry = col_self("Destroy", ...)
		if entry.dead then fail("Collection does not exist") end
		entry.dead = true
		local gone = entry.order
		local cb = entry.cbs.OnRemoved
		entry.members = {}
		entry.order = {}
		col_list[entry.id] = nil
		if cb and #gone > 0 then
			local token = entry.id
			col_handles[token] = { list = gone, cb = cb }
			rs.col_defer("destroyed", token, nil, nil)
		end
	end,
}

function M.CreateCollection(self, ...)
	local nargs = select("#", ...)
	local query, root = ...
	if root == nil then
		root = workspace
	elseif typeof(root) ~= "Instance" then
		fail("Unable to cast value to Object")
	end
	if nargs < 1 or query == nil then
		fail("Argument 1 missing or nil")
	end
	local qstr = rs.cast_str(query, 1)
	-- (QueryDescendants takes "", a collection doesn't, as recorded in Studio:
	-- "selector  error Expected at least one combinator or a filter")
	if qstr == "" then
		fail("Expected at least one combinator or a filter")
	end
	local ok, err = rs.query_validate(qstr)
	if not ok then
		fail(err)
	end
	col_next_id += 1
	local id = col_next_id
	local entry = {
		id = id,
		query = qstr,
		root = root,
		members = {},
		order = {},
		dead = false,
		initializing = true,
		cbs = {},
		handle = nil,
	}
	local members, order = col_compute(entry, true)
	entry.members = members
	entry.order = order
	local mt = {}
	local handle = rs.typed_object(mt)
	mt.__type = "CollectionHandle"
	mt.__tostring = function() return "Collection" end
	mt.__metatable = "The metatable is locked"
	mt.__index = function(_, key)
		if type(key) ~= "string" then
			error("invalid argument #2 (string expected, got " .. typeof(key) .. ")", 2)
		end
		if key == "Query" then
			if entry.dead then fail("Collection does not exist") end
			return entry.query
		elseif key == "Root" then
			if entry.dead then fail("Collection does not exist") end
			return entry.root
		end
		local m = col_methods[key]
		if m == nil then
			fail(key .. " is not a valid member of CollectionHandle")
		end
		return m
	end
	mt.__newindex = function(_, key, val)
		if key == "Query" or key == "Root" then
			fail("Collection." .. key .. " is read-only and cannot be written to")
		elseif type(val) ~= "function" then
			fail("Expected function, got " .. typeof(val))
		elseif type(key) ~= "string" or string.sub(key, 1, 2) ~= "On" then
			fail(tostring(key) .. " is not a valid signal name, must start with 'On'")
		elseif not col_callbacks[key] then
			fail(key .. " cannot be assigned to")
		elseif entry.cbs[key] then
			fail("Callback " .. key .. " already assigned")
		end
		if entry.dead then fail("Collection does not exist") end
		entry.cbs[key] = val
	end
	entry.handle = handle
	col_handles[handle] = entry
	col_list[id] = entry
	table.insert(col_order, id)
	rs.mark_collections(true)
	rs.col_defer("first_added", id, nil, nil)
	return handle
end

function M.GetCollections(self, ...)
	if select("#", ...) < 1 then fail("Argument 1 missing or nil") end
	local inst = ...
	if inst == nil then return {} end
	if typeof(inst) ~= "Instance" then fail("Unable to cast value to Object") end
	local out = {}
	for _, cid in col_order do
		local entry = col_list[cid]
		if entry and not entry.dead and entry.members[inst] and rs.query_matches(entry.root, entry.query, inst) then
			table.insert(out, entry.handle)
		end
	end
	return out
end

return M
