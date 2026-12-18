defmodule Mix.Tasks.Quill.Serve do
  @shortdoc "Starts the server: mix quill.serve [--listen IP:PORT ...]"
  use Mix.Task

  @impl true
  def run(args) do
    Mix.Task.run("app.start")
    {opts, [], []} = OptionParser.parse(args, strict: [listen: :keep])

    listen =
      case Keyword.get_values(opts, :listen) do
        [] -> ["127.0.0.1:7878"]
        given -> given
      end

    {:ok, _} =
      Quill.Server.start_link(
        path: "data/app.quill",
        passphrase: Quill.passphrase!(),
        certfile: "certs/server.pem",
        keyfile: "certs/server.key",
        listen: Enum.map(listen, &address/1)
      )

    Mix.shell().info("Quill listening on #{Enum.join(listen, ", ")}")
    Process.sleep(:infinity)
  end

  defp address(text) do
    [_, host, port] = Regex.run(~r/\A\[?(.*?)\]?:(\d+)\z/, text) || Mix.raise("use IP:PORT")
    {:ok, ip} = :inet.parse_address(String.to_charlist(host))
    {ip, String.to_integer(port)}
  end
end
