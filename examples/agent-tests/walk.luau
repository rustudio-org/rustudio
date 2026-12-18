-- Holding W for 2 s walks the player's character at least 5 studs.
--
-- The same file runs on the server and on the client at Play's start.
-- The client plays (VirtualInputManager presses W) and tells the server
-- where the character was; the server checks and ends the test with
-- StudioTestService:EndTest, the only side that can.
local Players = game:GetService("Players")
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")

if RunService:IsServer() then
	local report = Instance.new("RemoteEvent")
	report.Name = "AgentTestReport"
	report.Parent = ReplicatedStorage

	local _, from = report.OnServerEvent:Wait()
	local _, to = report.OnServerEvent:Wait()
	local moved = (to - from).Magnitude
	game:GetService("StudioTestService"):EndTest({
		ok = moved >= 5,
		reason = string.format("moved %.1f studs", moved),
	})
else
	local VirtualInputManager = game:GetService("VirtualInputManager")
	local report = ReplicatedStorage:WaitForChild("AgentTestReport")
	local character = Players.LocalPlayer.Character or Players.LocalPlayer.CharacterAdded:Wait()
	local root = character:WaitForChild("HumanoidRootPart")
	task.wait(1) -- the character lands

	report:FireServer(root.Position)
	VirtualInputManager:SendKeyEvent(true, Enum.KeyCode.W, false, game)
	task.wait(2)
	VirtualInputManager:SendKeyEvent(false, Enum.KeyCode.W, false, game)
	task.wait(0.5)
	report:FireServer(root.Position)
end
