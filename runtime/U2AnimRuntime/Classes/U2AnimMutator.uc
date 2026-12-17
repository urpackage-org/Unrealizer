class U2AnimMutator extends Mutator;

var U2AnimDirector Director;

function PostBeginPlay()
{
    Super.PostBeginPlay();
    if (!bDeleteMe)
        Director = Spawn(class'U2AnimDirector');
}

function Destroyed()
{
    if (Director != None)
        Director.Destroy();
    Super.Destroyed();
}

defaultproperties
{
    bAddToServerPackages=True
    GroupName="U2AnimRuntime"
    FriendlyName="Unreal II animation runtime"
    Description="Apply Golem animation rules to registered Unreal II meshes."
}
