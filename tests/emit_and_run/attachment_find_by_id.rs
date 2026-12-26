//! `photos.find(id)` on a `has_many_attached`, and the attachment it answers (#729).

use super::attachment_find_by_id_app as contract;

#[test]
fn a_photo_is_found_by_id_and_purged() {
    contract::app().run_ruby(contract::ASSERTIONS).assert_passes();
}

/// The receiver has no type the compiler reads, so the call keeps its name.
#[test]
fn an_untyped_receiver_finds_by_id_too() {
    let script = r##"widget = Widget.with_photos(["a", "b"])
photos = widget.photos
raise "by id" unless photos.find(photos.attachments[1].id).filename.to_s == "b.png"
raise "by block" unless photos.find { |photo| photo.filename.to_s == "a.png" }.filename.to_s == "a.png"
begin
  photos.find([1, 2])
  raise "a list was taken"
rescue NotImplementedError
end
"##;
    contract::app().run_ruby(script).assert_passes();
}

#[test]
fn a_controller_answers_the_photo_and_removes_it() {
    let app = contract::app()
        .write(
            "app/controllers/widgets_controller.rb",
            r##"class WidgetsController < ApplicationController
  skip_forgery_protection

  def photo
    widget = Widget.find(params[:id])
    photo = widget.photos.find(params[:photo_id])
    render json: { filename: photo.blob.filename.to_s }
  end

  def remove_photo
    widget = Widget.find(params[:id])
    photo = widget.photos.find(params[:photo_id])
    photo.purge
    head :ok
  end
end
"##,
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/widgets/:id/photos/:photo_id\", to: \"widgets#photo\"\n  delete \"/widgets/:id/photos/:photo_id\", to: \"widgets#remove_photo\"\nend\n",
        );
    let script = r##"require "stringio"
ask = ->(verb, path) do
  status, _headers, body = Main.run_rack("REQUEST_METHOD" => verb, "PATH_INFO" => path, "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
  [status, body.to_a.join]
end
widget = Widget.with_photos(["a", "b"])
id = widget.photos.attachments[1].id
path = "/widgets/#{widget.id}/photos/#{id}"
shown = ask.("GET", path)
raise shown.inspect unless shown == [200, '{"filename":"b.png"}']
raise "delete" unless ask.("DELETE", path)[0] == 200
raise "gone" unless ask.("GET", path)[0] == 404
"##;
    app.run_ruby(script).assert_passes();
}
