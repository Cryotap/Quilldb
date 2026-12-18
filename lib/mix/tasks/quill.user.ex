defmodule Mix.Tasks.Quill.User do
  @shortdoc "Manages users: mix quill.user add NAME ROLE | remove NAME"
  use Mix.Task

  @impl true
  def run(["add", name, role]) do
    Mix.Task.run("app.start")
    password = System.get_env("QUILL_PASSWORD") || Mix.raise("set QUILL_PASSWORD")

    case Quill.Users.put("data/app.quill", key(), name, role, password) do
      :ok -> Mix.shell().info("saved #{name}")
      {:error, message} -> Mix.raise(message)
    end
  end

  def run(["remove", name]) do
    Mix.Task.run("app.start")
    Quill.Users.delete("data/app.quill", key(), name)
  end
  def run(_), do: Mix.raise("usage: mix quill.user add NAME read|write|admin | remove NAME")

  defp key do
    case Quill.unlock("data/app.quill", Quill.passphrase!()) do
      {:ok, key} -> key
      {:error, message} -> Mix.raise(message)
    end
  end
end
