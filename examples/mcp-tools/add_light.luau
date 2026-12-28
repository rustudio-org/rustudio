local part = game
for name in string.gmatch(args.path, "[^.]+") do
	part = assert(part:FindFirstChild(name), "not found: " .. args.path)
end
local light = Instance.new("PointLight")
light.Color = Color3.new(1, 1, 1)
light.Brightness = args.brightness or 2
light.Parent = part
return light:GetFullName()
