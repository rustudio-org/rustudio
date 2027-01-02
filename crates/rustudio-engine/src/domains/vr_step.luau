local G = ...
local poses = {}
local enabled = false
return function()
    if not G.is_client() then return end
    local active = G.vr_enabled()
    if not active and not enabled then return end
    local vr = game:GetService("VRService")
    local input = game:GetService("UserInputService")
    if active ~= enabled then
        enabled = active
        for _, service in { vr, input } do
            G.fire(service, "Changed", "VREnabled")
            G.fire(service, "Changed:VREnabled")
        end
    end
    for _, name in { "Head", "LeftHand", "RightHand" } do
        local was = poses[name]
        local tracked = G.vr_pose_enabled(name)
        local kind = Enum.UserCFrame[name]
        if tracked ~= (was ~= nil) then G.fire(vr, "UserCFrameEnabled", kind, tracked) end
        local pose = tracked and G.vr_pose(name) or nil
        if pose and pose ~= was then
            G.fire(vr, "UserCFrameChanged", kind, pose)
            G.fire(input, "UserCFrameChanged", kind, pose)
        end
        poses[name] = pose
    end
end